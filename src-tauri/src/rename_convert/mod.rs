// ==============================================================================
// OWNERSHIP:
//   Rename-to-convert: rename `photo.png` to `photo.webp` in File Explorer,
//   anywhere on a local drive, and the file really becomes a WebP. In the
//   user's own folders (Desktop, Downloads, Documents, Pictures, Videos,
//   Music, plus any they add) renames from any app count. Wires the watcher, the
//   decision rule and the swap together, and talks to the shell
//   (notifications, the `+` options window).
// ==============================================================================
pub mod apply;
mod desktop;
pub(crate) mod queue;
pub mod rule;
pub(crate) mod self_renames;
pub(crate) mod shell_notice;
pub mod watch;

use crate::core::app_error::AppError;

use crate::core::conversion::registry::ConverterRegistry;
use crate::core::conversion::types::{find_descriptor, large_input, AssetFamily};
use crate::i18n::{join_sentences, tr, tr_n};
use crate::receipt::Tone;
use apply::{Job, QuickOptions};
use rule::Decision;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

static KNOWN_EXTENSIONS: OnceLock<HashSet<String>> = OnceLock::new();
static DEBUG_START: OnceLock<std::time::Instant> = OnceLock::new();

/// A folder conversion refuses beyond this many files: renaming a whole
/// library by accident should not send thousands of originals to the bin.
const MAX_FOLDER_FILES: usize = 2_000;

/// Number of sniff attempts on a rename before treating read failures as unreadable.
const SNIFF_ATTEMPTS: usize = 7;

/// Delay between transient sniff retries (~300 ms max across 6 waits).
const SNIFF_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// How long a renamed folder or file waits for Explorer to announce that
/// rename before moving it away. Explorer's notice comes 0.2 to 0.6 s after
/// the rename; 1.5 s after it Explorer is done even when no notice was seen.
pub(crate) const EXPLORER_RENAME_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// The pause after Explorer's notice. Renamed back with no pause, about one
/// rename in ten on the Desktop still got the error box.
pub(crate) const EXPLORER_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Includes the one request currently displayed.
const MAX_QUICK_REQUESTS: usize = 32;

struct QuickRequest {
    id: String,
    // Taken on Confirm or Cancel. Keep the front slot until Destroyed so
    // a second window cannot open while the first is closing.
    parked: Option<(Job, Claim)>,
}

pub struct RenameConvert {
    registry: Arc<ConverterRegistry>,
    pub enabled: AtomicBool,
    pub keep_original: AtomicBool,
    /// The app is closing (Quit, or an update): no file is swapped any more,
    /// and no job is admitted. Set and cleared while holding `in_flight`.
    quitting: AtomicBool,
    /// The files a job is working on, one job per file (normalized path keys).
    /// Entries are added by [`RenameConvert::claim`] and removed when the
    /// [`Claim`] is dropped.
    in_flight: Arc<Mutex<HashSet<String>>>,
    /// Jobs waiting for the `+` window, with their claims.
    ///
    /// Lock order: `in_flight` and `waiting` are never held together. A
    /// [`Claim`] locks `in_flight` when dropped, so a claim taken out of
    /// `waiting` is dropped only after that guard is gone.
    waiting: Mutex<VecDeque<QuickRequest>>,
    watcher: OnceLock<watch::Watcher>,
    /// How many files convert at once, single renames, menu copies, folder
    /// conversions and auto-convert folders together.
    pub(crate) slots: Arc<Slots>,
    /// Single renames and menu copies waiting for a worker.
    queue: queue::WorkQueue<Queued>,
    /// Files refused by a full queue since the last card about it.
    refused: std::sync::atomic::AtomicUsize,
    /// A card about refused files is about to be shown.
    refused_card: AtomicBool,
    /// Successful renames in a burst, folded into one card (see `converted`).
    burst: Mutex<Burst>,
}

/// Renames that finish close together share one card: the first shows on
/// its own, the rest are counted until the burst goes quiet.
#[derive(Default)]
struct Burst {
    last: Option<std::time::Instant>,
    more: usize,
    card_pending: bool,
}

/// Successes this close to the previous one belong to the same burst.
const BURST_GAP: std::time::Duration = std::time::Duration::from_secs(2);

/// What to do with one success, given the burst so far.
#[derive(Debug, PartialEq, Eq)]
enum BurstStep {
    /// Show this file's own card.
    Show,
    /// Count it; a summary card is already on its way.
    Count,
    /// Count it and start the summary card.
    StartSummary,
}

fn burst_step(burst: &mut Burst, now: std::time::Instant) -> BurstStep {
    let in_burst = burst
        .last
        .is_some_and(|t| now.saturating_duration_since(t) < BURST_GAP);
    burst.last = Some(now);
    if !in_burst && !burst.card_pending {
        return BurstStep::Show;
    }
    burst.more += 1;
    if burst.card_pending {
        BurstStep::Count
    } else {
        burst.card_pending = true;
        BurstStep::StartSummary
    }
}

/// A job waiting for a pool worker, with its options and its claim.
struct Queued {
    job: Job,
    options: QuickOptions,
    claim: Claim,
}

/// At most this many single jobs wait for a worker; beyond it a rename is
/// given its name back (fail closed) rather than queued without end.
const MAX_QUEUED: usize = MAX_FOLDER_FILES;

/// A pool worker with nothing to do for this long ends.
const WORKER_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// One job's hold on a file: while it lives, no other job takes that file.
/// Dropping it gives the file back, on every path (done, failed, cancelled,
/// a window that never opened). Moved, never cloned.
pub(crate) struct Claim {
    in_flight: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// A counting gate: the whole app converts a few files at a time. Pool
/// workers (single renames, menu copies), folder workers and auto-convert
/// folders each take a slot per file, so bursts share one bound.
pub(crate) struct Slots {
    used: Mutex<usize>,
    freed: std::sync::Condvar,
    max: usize,
}

pub(crate) struct Slot<'a>(&'a Slots);

impl Slots {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            used: Mutex::new(0),
            freed: std::sync::Condvar::new(),
            max: max.max(1),
        }
    }

    /// Waits for a free slot. `None` once `give_up` says so: the job then
    /// runs straight into its own stop check and changes nothing.
    pub(crate) fn take(&self, give_up: impl Fn() -> bool) -> Option<Slot<'_>> {
        let mut used = self.used.lock().unwrap();
        loop {
            if *used < self.max {
                *used += 1;
                return Some(Slot(self));
            }
            if give_up() {
                return None;
            }
            used = self
                .freed
                .wait_timeout(used, std::time::Duration::from_millis(100))
                .unwrap()
                .0;
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.0.used.lock().unwrap() -= 1;
        self.0.freed.notify_one();
    }
}

/// One watched folder, for the settings list.
#[derive(serde::Serialize)]
pub struct WatchedFolder {
    pub path: String,
    /// One of the user's own folders: always watched, cannot be removed.
    pub builtin: bool,
    /// Renames in it are heard right now. False while the folder is not
    /// there (a USB stick that is out, a network share that is down); the
    /// watch keeps trying and this turns true once it is back.
    pub watching: bool,
}

#[derive(serde::Serialize)]
pub struct QuickJobInfo {
    pub name: String,
    pub source: String,
    pub target: String,
    pub family: String,
    /// Over 100 MB: the window asks before converting.
    pub large_bytes: Option<u64>,
    /// `@N` in the name: the window starts its longest-side field at N.
    /// What the window then sends is what runs (see [`confirmed_job`]).
    pub max_size: Option<u32>,
    /// What the engine lets the user set for this target; the window shows
    /// the ones marked `quick`.
    pub options: Vec<&'static crate::core::conversion::options::OptionSpec>,
}

impl RenameConvert {
    pub fn new(registry: Arc<ConverterRegistry>) -> Arc<Self> {
        let _ = DEBUG_START.get_or_init(std::time::Instant::now);
        let mut known = HashSet::new();
        for family in [AssetFamily::Image, AssetFamily::Audio, AssetFamily::Video] {
            if let Some(h) = registry.get_handler(&family) {
                for d in h.format_descriptors() {
                    known.insert(d.canonical_extension.to_string());
                    known.extend(d.aliases.iter().map(|a| a.to_string()));
                }
            }
        }
        let _ = KNOWN_EXTENSIONS.set(known);
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        Arc::new(Self {
            registry,
            enabled: AtomicBool::new(true),
            keep_original: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            waiting: Mutex::new(VecDeque::new()),
            watcher: OnceLock::new(),
            slots: Arc::new(Slots::new(workers)),
            queue: queue::WorkQueue::new(workers, MAX_QUEUED, WORKER_IDLE),
            refused: std::sync::atomic::AtomicUsize::new(0),
            refused_card: AtomicBool::new(false),
            burst: Mutex::new(Burst::default()),
        })
    }

    /// Starts the folder watchers and the dispatcher thread.
    pub fn start(self: &Arc<Self>, app: AppHandle) {
        let (tx, rx) = std::sync::mpsc::channel::<watch::Rename>();
        let watcher = watch::Watcher::new(tx, quick_filter);
        watcher.set_folders(&self.all_folders(&crate::settings::load(&app).rename_folders));
        let _ = self.watcher.set(watcher);
        let this = Arc::clone(self);
        std::thread::Builder::new()
            .name("zc-rename-convert".into())
            .spawn(move || {
                for event in rx {
                    // While quitting, a rename is left as it is, as if the
                    // app were already closed.
                    if !this.quitting.load(Ordering::SeqCst) {
                        if may_convert(this.enabled.load(Ordering::Relaxed), &event) {
                            this.handle(&app, event);
                        } else if crate::watch_folders::is_watched_path(&event.old)
                            && is_directory_rename_target(&event.new)
                        {
                            crate::watch_folders::state(&app)
                                .on_directory_renamed(&app, &event.old, &event.new);
                        }
                    }
                }
            })
            .ok();
    }

    fn handle(self: &Arc<Self>, app: &AppHandle, event: watch::Rename) {
        if self_renames::consume(&event.old, &event.new) {
            debug(&format!("self-rename {:?}; ignored", event));
            return;
        }
        if event.new.is_dir() {
            self.handle_folder(app, &event);
            return;
        }
        if crate::watch_folders::is_watched_path(&event.old)
            && is_directory_rename_target(&event.new)
        {
            crate::watch_folders::state(app).on_directory_renamed(app, &event.old, &event.new);
            return;
        }
        if !rule::may_need_sniff(&event.old, &event.new, |id| self.known(id)) {
            return;
        }
        // Nothing is left under the new name: there is nothing to convert or
        // give back. This is usually ZeroConverter's own swap after a
        // conversion (`b.webp` back to `b.png`, then into the Recycle Bin)
        // seen after the bin took it. Checked before the read retries: in a
        // burst of hundreds, waiting on each missing file held up every
        // rename behind them for a minute or more.
        if is_gone(&event.new) {
            debug(&format!("event {:?} gone; ignored", event));
            return;
        }
        // Explorer or antivirus may still hold the file for a moment after the rename.
        let content = retry_read(
            SNIFF_ATTEMPTS,
            SNIFF_RETRY_DELAY,
            || crate::core::sniff::try_sniff_file(&event.new),
            std::thread::sleep,
        )
        .map_or(rule::Content::Unreadable, |kind| {
            kind.map_or(rule::Content::Unknown, rule::Content::Known)
        });
        let admitted_id = apply::capture_identity(&event.new);
        debug(&format!("event {:?} content={content:?}", event));
        // Taken away while it was being read.
        if content == rule::Content::Unreadable && is_gone(&event.new) {
            debug("gone before it could be read; ignored");
            return;
        }
        let decision = rule::decide(
            &event.old,
            &event.new,
            content,
            |id| self.known(id),
            |s, t| self.can_route(s, t),
        );
        debug(&format!("decision {decision:?}"));
        match decision {
            Decision::Ignore => {}
            Decision::Restore => {
                let _ = restore(&event.new, &event.old, event.at, admitted_id);
            }
            Decision::Unsupported { .. }
            | Decision::Unreadable
            | Decision::Mismatch { .. }
            | Decision::FolderOnlyWatch => {
                let restored = restore(&event.new, &event.old, event.at, admitted_id);
                if let Some((title, body)) =
                    decision_notice(&decision, &event.old, &event.new, restored)
                {
                    notify(app, Tone::Warning, &title, &body);
                }
            }
            Decision::Convert {
                source,
                target,
                modifiers,
                final_path,
            } => {
                if modifiers.max_size.is_some()
                    && (self.registry.resolve_family(&source) != AssetFamily::Image
                        || self.registry.needs_ffmpeg(&AssetFamily::Image, &target))
                {
                    let restored = restore(&event.new, &event.old, event.at, admitted_id);
                    let body = if restored {
                        tr("rename.sizePicturesBody", &[])
                    } else {
                        tr("rename.stillNamed", &[("name", &base_name(&event.new))])
                    };
                    notify(
                        app,
                        Tone::Warning,
                        &tr("rename.sizePicturesTitle", &[]),
                        &body,
                    );
                    return;
                }
                let Some(admitted_id) = admitted_id else {
                    // Unreadable, so there is no telling it is still the
                    // renamed file: it keeps the new name, and the notice says so.
                    let restored = restore(&event.new, &event.old, event.at, None);
                    if let Some((title, body)) =
                        decision_notice(&Decision::Unreadable, &event.old, &event.new, restored)
                    {
                        notify(app, Tone::Warning, &title, &body);
                    }
                    return;
                };
                let job = self.build_rename_job(
                    &event.old,
                    &event.new,
                    &source,
                    target,
                    modifiers,
                    &final_path,
                    Some(event.at),
                    Some(admitted_id),
                );
                // Another job has this file, or the app is closing.
                let Some(claim) = self.claim(&job.current) else {
                    return;
                };
                // Over 100 MB the options window doubles as the question.
                if modifiers.ask_options || large_input(&job.current).is_some() {
                    self.ask(app, job, claim);
                } else {
                    self.spawn(app.clone(), job, QuickOptions::default(), claim);
                }
            }
        }
    }

    /// Takes `path` for one job. `None` when another job has it, or once the
    /// app is quitting (read under the same lock `shut_down` sets it under).
    pub(crate) fn claim(&self, path: &Path) -> Option<Claim> {
        let key = crate::watch_folders::norm_path_key(&path.to_string_lossy());
        let mut in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if self.quitting.load(Ordering::SeqCst) || key.is_empty() || !in_flight.insert(key.clone())
        {
            return None;
        }
        Some(Claim {
            in_flight: Arc::clone(&self.in_flight),
            key,
        })
    }

    /// Only the first request opens a window. On overflow or Quit the
    /// caller gets the job and its claim back outside the waiting lock.
    #[allow(clippy::result_large_err)]
    fn park(&self, job: Job, claim: Claim) -> Result<(String, bool), (Job, Claim)> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if self.quitting.load(Ordering::SeqCst) || waiting.len() >= MAX_QUICK_REQUESTS {
            return Err((job, claim));
        }
        let first = waiting.is_empty();
        let id = uuid::Uuid::new_v4().simple().to_string();
        waiting.push_back(QuickRequest {
            id: id.clone(),
            parked: Some((job, claim)),
        });
        Ok((id, first))
    }

    fn unpark(&self, id: &str) -> Option<(Job, Claim)> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting
            .front_mut()
            .filter(|request| request.id == id)?
            .parked
            .take()
    }

    fn advance_quick(&self, id: &str) -> Option<String> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let front = waiting.front()?;
        if front.id != id || front.parked.is_some() || self.quitting.load(Ordering::SeqCst) {
            return None;
        }
        waiting.pop_front();
        waiting.front().map(|request| request.id.clone())
    }

    pub fn quick_closed(self: &Arc<Self>, app: &AppHandle, id: &str) {
        self.quick_cancel(id);
        if let Some(next) = self.advance_quick(id) {
            self.open_quick_window(app, &next);
        }
    }

    fn ask(self: &Arc<Self>, app: &AppHandle, job: Job, claim: Claim) {
        match self.park(job, claim) {
            Ok((id, true)) => self.open_quick_window(app, &id),
            Ok((_, false)) => {}
            Err((job, claim)) if !self.quitting.load(Ordering::SeqCst) => {
                self.refuse_queued(app, job, claim);
            }
            Err((job, _claim)) => {
                // No wait for Explorer's notice: the app is closing.
                if !job.from_menu && apply::restore_verified(&job) {
                    shell_notice::file_restored(&job.current, &job.original);
                }
            }
        }
    }

    fn should_keep_original(&self, has_keep_mark: bool) -> bool {
        keep_original_for(self.keep_original.load(Ordering::Relaxed), has_keep_mark)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_rename_job(
        &self,
        old: &Path,
        new: &Path,
        source: &str,
        target: String,
        modifiers: rule::Modifiers,
        final_path: &Path,
        renamed_at: Option<std::time::Instant>,
        admitted_id: Option<apply::FileIdentity>,
    ) -> Job {
        let keep_original = self.should_keep_original(modifiers.keep_original);
        Job {
            current: new.to_path_buf(),
            original: old.to_path_buf(),
            final_path: apply::final_path_for(final_path, old, keep_original),
            source: self.canonical(source),
            target,
            keep_original,
            max_size: modifiers.max_size,
            from_menu: false,
            renamed_at,
            admitted_id,
        }
    }

    /// The spelling a converter was built for (`jpeg` → `jpg`).
    pub(crate) fn canonical(&self, source: &str) -> String {
        let family = self.registry.resolve_family(source);
        self.registry
            .get_handler(&family)
            .and_then(|h| {
                find_descriptor(h.format_descriptors(), source)
                    .map(|d| d.canonical_extension.to_string())
            })
            .unwrap_or_else(|| source.to_string())
    }

    /// `Holiday` → `Holiday.webp` converts once and restores `Holiday`.
    /// `A` → `A.webp!` (or `New folder` → `A.webp!`) settles `A` on disk and
    /// registers continuous auto-conversion.
    fn handle_folder(self: &Arc<Self>, app: &AppHandle, event: &watch::Rename) {
        let Some(plan) = rule::decide_folder(&event.old, &event.new, |id| self.writable(id)) else {
            crate::watch_folders::state(app).on_directory_renamed(app, &event.old, &event.new);
            return;
        };
        let at = event.at;
        debug(&format!(
            "folder event received {:?} -> {plan:?} queued={:?}",
            event.new,
            at.elapsed()
        ));
        let name = plan
            .settled_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let upper = plan.target.to_uppercase();
        if let Some((title, body)) = folder_refusal(&plan) {
            // Put back `event.old` (never a refused/reserved `settled_path` like `CON`).
            let Some(restored_dir) = rename_back(&event.new, &event.old, at) else {
                return;
            };
            let old_display = base_name(&event.old);
            let body = if restored_dir == event.old {
                tr(
                    body,
                    &[
                        ("name", &old_display),
                        ("plain", &format!("{old_display}.{}", plan.target)),
                    ],
                )
            } else {
                tr(
                    "autoConvert.folderStillNamed",
                    &[("name", &base_name(&restored_dir))],
                )
            };
            notify(app, Tone::Warning, &tr(title, &[]), &body);
            return;
        }
        let Some(folder) = rename_back(&event.new, &plan.settled_path, at) else {
            return;
        };
        if plan.modifiers.auto_watch {
            self.handle_auto_watch_folder(app, event, &plan, &folder, &name, &upper);
            return;
        }

        let Some(mut batch) = self.plan_folder(&folder, &plan) else {
            notify(
                app,
                Tone::Warning,
                &tr("rename.folderTooBigTitle", &[("name", &name)]),
                &tr(
                    "rename.folderTooBigBody",
                    &[("max", &MAX_FOLDER_FILES.to_string())],
                ),
            );
            return;
        };
        let this = Arc::clone(self);
        let app = app.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let counts = this.run_folder(&mut batch, &plan, at);
            if counts.no_ffmpeg > 0 {
                crate::tray::open_settings(&app, "video");
            }
            if counts == FolderCounts::default() {
                notify(
                    &app,
                    Tone::Warning,
                    &tr("rename.folderNothingTitle", &[("name", &name)]),
                    &if batch.large > 0 {
                        tr("rename.folderNothingLarge", &[])
                    } else {
                        tr("rename.folderNothingNone", &[("format", &upper)])
                    },
                );
            } else {
                let (tone, body) = folder_summary(
                    &counts,
                    batch.large,
                    batch.taken,
                    batch.keep,
                    started.elapsed(),
                );
                notify(&app, tone, &format!("{name} → {upper}"), &body);
            }
            debug(&format!(
                "folder card sent {folder:?} since_event={:?}",
                at.elapsed()
            ));
        });
    }

    fn handle_auto_watch_folder(
        self: &Arc<Self>,
        app: &AppHandle,
        event: &watch::Rename,
        plan: &rule::FolderConvert,
        folder: &Path,
        name: &str,
        upper: &str,
    ) {
        if folder != plan.settled_path {
            let body = if plan.settled_path.exists() {
                tr(
                    "autoConvert.folderCollisionBody",
                    &[("name", name), ("current", &base_name(folder))],
                )
            } else {
                tr(
                    "autoConvert.folderStillNamed",
                    &[("name", &base_name(folder))],
                )
            };
            notify(app, Tone::Warning, &format!("{name} → {upper}"), &body);
            return;
        }
        if plan.modifiers.max_size.is_some()
            && (!self.writes(&AssetFamily::Image, &plan.target)
                || self
                    .registry
                    .needs_ffmpeg(&AssetFamily::Image, &plan.target))
        {
            notify(
                app,
                Tone::Warning,
                &tr("rename.sizePicturesTitle", &[]),
                &tr("rename.sizePicturesBody", &[]),
            );
            return;
        }

        let watch_state = crate::watch_folders::state(app);
        // Master switch off: on for this folder only; folders the user
        // paused stay paused.
        let _ = watch_state.enable_only_for(app, folder, Some(&event.old));
        let recycle_original = !self.should_keep_original(plan.modifiers.keep_original);
        match watch_state.upsert_from_explorer(
            app,
            Some(&event.old),
            folder,
            &plan.target,
            recycle_original,
            plan.modifiers.max_size,
        ) {
            Ok(saved_rule) => {
                if watch_state.target_may_need_ffmpeg(&saved_rule.target_format)
                    && crate::core::handlers::video::ffmpeg::locate().is_none()
                {
                    crate::tray::open_settings(app, "video");
                }
                notify(
                    app,
                    Tone::Success,
                    &tr(
                        "autoConvert.startedTitle",
                        &[("name", name), ("format", upper)],
                    ),
                    &tr(
                        "autoConvert.startedBody",
                        &[("name", name), ("format", upper)],
                    ),
                );
            }
            Err(err) => {
                notify(app, Tone::Warning, &format!("{name} → {upper}"), &err);
            }
        }
    }

    /// The files of `folder` that become `plan.target`. `None` when the
    /// folder holds too many files.
    fn plan_folder(&self, folder: &Path, plan: &rule::FolderConvert) -> Option<FolderPlan> {
        let started = Instant::now();
        let files = folder_files(folder);
        debug(&format!(
            "folder scan {folder:?} files={} elapsed={:?}",
            files.len(),
            started.elapsed()
        ));
        if files.len() > MAX_FOLDER_FILES {
            return None;
        }
        Some(FolderPlan {
            files: files.into_iter(),
            keep: self.should_keep_original(plan.modifiers.keep_original),
            ..Default::default()
        })
    }

    // Plan in scan order so a.png and a.jpg still compete for a.webp in
    // that order. Each worker can start as soon as its own job is ready.
    fn next_folder_job(&self, batch: &mut FolderPlan, plan: &rule::FolderConvert) -> Option<Job> {
        for file in batch.files.by_ref() {
            let Some(content) = crate::core::sniff::sniff_file(&file) else {
                continue;
            };
            if crate::core::sniff::same_format(content, &plan.target)
                || !self.can_route(content, &plan.target)
                || (plan.modifiers.max_size.is_some()
                    && (self.registry.resolve_family(content) != AssetFamily::Image
                        || self
                            .registry
                            .needs_ffmpeg(&AssetFamily::Image, &plan.target)))
            {
                continue;
            }
            // A folder convert never asks per file: large ones wait for
            // the user to convert them one by one.
            if large_input(&file).is_some() {
                batch.large += 1;
                continue;
            }
            let final_path = file.with_extension(&plan.target);
            if final_path.exists()
                || !batch
                    .claimed
                    .insert(final_path.to_string_lossy().to_lowercase())
            {
                batch.taken += 1;
                continue;
            }
            let Some(admitted_id) = apply::capture_identity(&file) else {
                continue;
            };
            return Some(Job {
                current: file.clone(),
                original: file,
                final_path,
                source: self.canonical(content),
                target: plan.target.clone(),
                keep_original: batch.keep,
                max_size: plan.modifiers.max_size,
                from_menu: false,
                renamed_at: None,
                admitted_id: Some(admitted_id),
            });
        }
        None
    }

    /// Converts the jobs where they lie, a few at a time.
    fn run_folder(
        &self,
        batch: &mut FolderPlan,
        plan: &rule::FolderConvert,
        at: Instant,
    ) -> FolderCounts {
        let workers = self.slots.max.min(batch.files.len());
        let next = Mutex::new(batch);
        let ffmpeg = Slots::new(1);
        let first = std::sync::Once::new();
        let last = Mutex::new(None);
        let (done, failed, not_binned, stopped, no_ffmpeg, busy) = (
            std::sync::atomic::AtomicUsize::new(0),
            std::sync::atomic::AtomicUsize::new(0),
            std::sync::atomic::AtomicUsize::new(0),
            std::sync::atomic::AtomicUsize::new(0),
            std::sync::atomic::AtomicUsize::new(0),
            std::sync::atomic::AtomicUsize::new(0),
        );
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let job = {
                        let mut batch = next.lock().unwrap_or_else(|e| e.into_inner());
                        let started = Instant::now();
                        let job = self.next_folder_job(&mut batch, plan);
                        batch.planning += started.elapsed();
                        job
                    };
                    let Some(job) = job else { break };
                    // A file another job is converting is left to it; once
                    // the app is quitting nothing more starts.
                    let Some(claim) = self.claim(&job.current) else {
                        let counter = if self.stopped() { &stopped } else { &busy };
                        counter.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    // FFmpeg uses every core. Wait for it before taking one
                    // of the slots shared with other folders and single jobs.
                    let family = self.registry.resolve_family(&job.source);
                    let _encoder = (family == AssetFamily::Video
                        || self.registry.needs_ffmpeg(&family, &job.target))
                    .then(|| ffmpeg.take(|| self.stopped()));
                    let slot = self.slots.take(|| self.stopped());
                    first.call_once(|| {
                        debug(&format!(
                            "folder first job start {:?} since_event={:?}",
                            job.current,
                            at.elapsed()
                        ))
                    });
                    let result =
                        apply::run_unless(&job, &self.registry, &QuickOptions::default(), &|| {
                            self.stopped()
                        });
                    *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(at.elapsed());
                    drop(slot);
                    drop(claim);
                    let counter = match &result {
                        Ok(d) => {
                            if !job.keep_original && !d.original_recycled {
                                not_binned.fetch_add(1, Ordering::Relaxed);
                            }
                            &done
                        }
                        Err(AppError::Cancelled) => &stopped,
                        Err(e) if needs_ffmpeg(e) => &no_ffmpeg,
                        Err(e) => {
                            debug(&format!("folder job {:?} failed: {e}", job.current));
                            &failed
                        }
                    };
                    counter.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        let batch = next.into_inner().unwrap_or_else(|e| e.into_inner());
        debug(&format!(
            "folder planning {:?} elapsed={:?}",
            plan.settled_path, batch.planning
        ));
        if let Some(end) = last.into_inner().unwrap_or_else(|e| e.into_inner()) {
            debug(&format!(
                "folder last job end {:?} since_event={end:?}",
                plan.settled_path
            ));
        }
        FolderCounts {
            done: done.into_inner(),
            failed: failed.into_inner(),
            not_binned: not_binned.into_inner(),
            stopped: stopped.into_inner(),
            no_ffmpeg: no_ffmpeg.into_inner(),
            busy: busy.into_inner(),
        }
    }

    /// Hands a job to the worker pool: a fixed number of threads, however
    /// many files arrive at once. A full queue gives the file its name back.
    fn spawn(self: &Arc<Self>, app: AppHandle, job: Job, options: QuickOptions, claim: Claim) {
        let run: queue::Run<Queued> = {
            let (this, app) = (Arc::clone(self), app.clone());
            Arc::new(move |queued| this.run_job(&app, queued))
        };
        let queued = Queued {
            job,
            options,
            claim,
        };
        if let Err(refused) = self.queue.push(queued, &run, &queue::spawn_thread) {
            self.refuse_queued(&app, refused.job, refused.claim);
        }
    }

    /// Runs one job on a pool worker and shows its card.
    fn run_job(&self, app: &AppHandle, queued: Queued) {
        let Queued {
            job,
            options,
            claim,
        } = queued;
        let this = self;
        {
            // Held until the job is over, whatever way it ends.
            let _claim = claim;
            let from = job
                .original
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let menu = job.from_menu;
            let stop = || {
                if menu {
                    this.quitting.load(Ordering::Relaxed)
                } else {
                    this.stopped()
                }
            };
            // Waits its turn in a burst; a stop while waiting skips the wait.
            let _slot = this.slots.take(stop);
            let result = outcome_or_name_back(&job, || {
                apply::run_outcome(&job, &this.registry, &options, &stop)
            });
            if let Err(ref failure) = result {
                debug_args(format_args!(
                    "job failed code={} restored={}",
                    failure.error.code(),
                    failure.restored
                ));
                if failure.restored && !menu && !this.quitting.load(Ordering::Relaxed) {
                    shell_notice::file_restored(&job.current, &job.original);
                }
            }
            match result {
                Ok(done) => {
                    if !job.from_menu {
                        let kept = done.kept_original.as_deref();
                        shell_notice::file_converted(
                            &job.current,
                            &done.final_path,
                            kept.unwrap_or(&job.original),
                            kept.is_some(),
                        );
                    }
                    let to = done
                        .final_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    this.converted(
                        app,
                        &format!("{from} → {to}"),
                        &success_card_body(job.keep_original, &done),
                    );
                }
                Err(failure) => match failure.error {
                    AppError::Cancelled => notify(
                        app,
                        Tone::Warning,
                        &tr("rename.notConvertedTitle", &[]),
                        &tr(
                            "rename.notConvertedBody",
                            &[
                                ("from", &from),
                                (
                                    "reason",
                                    &tr(
                                        if this.quitting.load(Ordering::Relaxed) {
                                            "rename.reasonClosing"
                                        } else {
                                            "rename.reasonOff"
                                        },
                                        &[],
                                    ),
                                ),
                            ],
                        ),
                    ),
                    e if needs_ffmpeg(&e) => {
                        crate::tray::open_settings(app, "video");
                        notify(
                            app,
                            Tone::Warning,
                            &tr("rename.ffmpegTitle", &[]),
                            &join_sentences(&[
                                tr("rename.ffmpegBody", &[("from", &from)]),
                                if !menu && failure.restored {
                                    tr("rename.nameBack", &[])
                                } else {
                                    String::new()
                                },
                            ]),
                        )
                    }
                    e => {
                        // Say where the file really is, not where it should be.
                        let place = if failure.restored {
                            tr("rename.nameBack", &[])
                        } else if job.current.exists() {
                            tr("rename.stillNamed", &[("name", &base_name(&job.current))])
                        } else {
                            String::new()
                        };
                        notify(
                            app,
                            Tone::Failure,
                            &tr("rename.failedTitle", &[]),
                            &join_sentences(&[
                                tr(
                                    "rename.failedBody",
                                    &[("from", &from), ("error", &e.to_string())],
                                ),
                                place,
                            ]),
                        )
                    }
                },
            }
        }
    }

    /// The queue was full (thousands of renames at once): the file gets its
    /// name back now, and one card per burst says how many did.
    fn refuse_queued(self: &Arc<Self>, app: &AppHandle, job: Job, claim: Claim) {
        give_name_back(&job, true);
        drop(claim);
        self.refused.fetch_add(1, Ordering::SeqCst);
        if self.refused_card.swap(true, Ordering::SeqCst) {
            return;
        }
        let (this, app) = (Arc::clone(self), app.clone());
        let spawned = std::thread::Builder::new()
            .name("zc-queue-full".into())
            .spawn(move || {
                // Let the burst end, then say it once.
                std::thread::sleep(std::time::Duration::from_secs(2));
                this.refused_card.store(false, Ordering::SeqCst);
                let count = this.refused.swap(0, Ordering::SeqCst);
                if count > 0 {
                    notify(
                        &app,
                        Tone::Warning,
                        &tr("rename.queueFullTitle", &[]),
                        &tr("rename.queueFullBody", &[("count", &count.to_string())]),
                    );
                }
            });
        if spawned.is_err() {
            self.refused_card.store(false, Ordering::SeqCst);
        }
    }

    /// One converted file. Alone it gets its own card; in a burst (many files
    /// renamed at once) the first shows and the rest become one card that
    /// says how many, once the burst goes quiet.
    fn converted(&self, app: &AppHandle, title: &str, body: &str) {
        let step = {
            let mut burst = self.burst.lock().unwrap_or_else(|e| e.into_inner());
            burst_step(&mut burst, std::time::Instant::now())
        };
        debug_args(format_args!("job succeeded card={step:?}"));
        match step {
            BurstStep::Show => notify(app, Tone::Success, title, body),
            BurstStep::Count => {}
            BurstStep::StartSummary => {
                let handle = app.clone();
                let this = state(&handle);
                let spawned = std::thread::Builder::new()
                    .name("zc-burst-card".into())
                    .spawn(move || loop {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        let count = {
                            let mut burst = this.burst.lock().unwrap_or_else(|e| e.into_inner());
                            let quiet = burst.last.is_none_or(|t| t.elapsed() >= BURST_GAP);
                            if !quiet {
                                continue;
                            }
                            burst.card_pending = false;
                            std::mem::take(&mut burst.more)
                        };
                        if count > 0 {
                            debug_args(format_args!("summary count={count}"));
                            notify(
                                &handle,
                                Tone::Success,
                                &tr("rename.burstDoneTitle", &[("count", &count.to_string())]),
                                &tr("rename.burstDoneBody", &[]),
                            );
                        }
                        break;
                    });
                if spawned.is_err() {
                    let mut burst = self.burst.lock().unwrap_or_else(|e| e.into_inner());
                    burst.card_pending = false;
                    burst.more = 0;
                    drop(burst);
                    notify(app, Tone::Success, title, body);
                }
            }
        }
    }

    /// Off, or the app is quitting: jobs that have not swapped stop.
    fn stopped(&self) -> bool {
        !self.enabled.load(Ordering::Relaxed) || self.quitting.load(Ordering::Relaxed)
    }

    /// Before the app closes: no file is swapped from now on, renames waiting
    /// for the options window get their names back, and a swap already under
    /// way may finish (up to `max`).
    ///
    /// Every job either was admitted before `quitting` was set (and is
    /// drained here or finishes on its own) or sees it and is refused: a
    /// claim reads it under `in_flight`, a park under `waiting`, and the two
    /// locks are never held together.
    pub fn shut_down(&self, max: std::time::Duration) {
        {
            let _in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            self.quitting.store(true, Ordering::SeqCst);
        }
        let parked: Vec<(Job, Claim)> = self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .filter_map(|request| request.parked)
            .collect();
        for (job, claim) in parked {
            give_name_back(&job, false);
            drop(claim);
        }
        // Jobs that have not reached a worker do not start.
        for Queued { job, claim, .. } in self.queue.drain() {
            give_name_back(&job, false);
            drop(claim);
        }
        let deadline = std::time::Instant::now() + max;
        while !self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// The app did not close after all (an update failed to install): jobs
    /// are admitted and files swapped again.
    pub fn resume(&self) {
        let _in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        self.quitting.store(false, Ordering::SeqCst);
    }

    pub fn quick_info(&self, id: &str) -> Option<QuickJobInfo> {
        let waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let (job, _) = waiting
            .front()
            .filter(|request| request.id == id)?
            .parked
            .as_ref()?;
        let family = self.registry.resolve_family(&job.source);
        let options = self
            .registry
            .get_handler(&family)
            .map(|handler| handler.output_options(&job.target))
            .unwrap_or_default();
        Some(QuickJobInfo {
            name: job.original.file_name()?.to_string_lossy().into_owned(),
            source: job.source.clone(),
            target: job.target.clone(),
            family: format!("{family:?}").to_lowercase(),
            large_bytes: large_input(&job.current),
            max_size: job.max_size,
            options,
        })
    }

    pub fn quick_confirm(self: &Arc<Self>, app: &AppHandle, id: &str, mut options: QuickOptions) {
        let parked = self.unpark(id);
        if let Some((job, claim)) = parked {
            let job = confirmed_job(job, &mut options);
            self.spawn(app.clone(), job, options, claim);
        }
    }

    pub fn quick_cancel(&self, id: &str) {
        self.cancel_parked(id);
    }

    /// Gives a parked job's file its name back (when it is still the same
    /// file) and lets it go. Returns the name it had and whether it is back
    /// under it; `None` when no job waits under `id`.
    fn cancel_parked(&self, id: &str) -> Option<(String, bool)> {
        let (job, claim) = self.unpark(id)?;
        let restored = give_name_back(&job, true);
        drop(claim);
        Some((base_name(&job.original), restored))
    }

    /// The `+` window could not be opened: the file gets its name back and
    /// a card says why. Off the calling thread, which may be the main
    /// thread: the wait for Explorer's notice can take a second or more.
    fn quick_window_failed(self: &Arc<Self>, app: &AppHandle, id: &str) {
        debug(&format!("options window for {id} could not be opened"));
        let (this, handle, owned) = (Arc::clone(self), app.clone(), id.to_string());
        let spawned = std::thread::Builder::new()
            .name("zc-quick-failed".into())
            .spawn(move || {
                if let Some((title, body)) = this.window_failed_card(&owned) {
                    notify(&handle, Tone::Failure, &title, &body);
                }
                this.quick_closed(&handle, &owned);
            });
        if spawned.is_err() {
            // No thread to spare: give the name back here rather than never.
            self.quick_closed(app, id);
        }
    }

    /// Cancels the parked job of a window that never opened and words the
    /// card for it.
    fn window_failed_card(&self, id: &str) -> Option<(String, String)> {
        let (from, restored) = self.cancel_parked(id)?;
        Some((
            tr("rename.failedTitle", &[]),
            join_sentences(&[
                tr(
                    "rename.failedBody",
                    &[
                        ("from", &from),
                        ("error", "the options window could not be opened"),
                    ],
                ),
                if restored {
                    tr("rename.nameBack", &[])
                } else {
                    String::new()
                },
            ]),
        ))
    }

    fn all_folders(&self, extra: &[String]) -> Vec<PathBuf> {
        let mut all = watch::user_folders();
        all.extend(extra.iter().map(PathBuf::from));
        all
    }

    /// The user's own folders first, then the ones they added.
    pub fn folders(&self, app: &AppHandle) -> Vec<WatchedFolder> {
        let watching = |path: &Path| self.watcher.get().is_some_and(|w| w.is_watching(path));
        let builtin = watch::user_folders().into_iter().map(|p| WatchedFolder {
            watching: watching(&p),
            path: p.to_string_lossy().into_owned(),
            builtin: true,
        });
        let extra = crate::settings::load(app)
            .rename_folders
            .into_iter()
            .map(|path| WatchedFolder {
                watching: watching(Path::new(&path)),
                path,
                builtin: false,
            });
        builtin.chain(extra).collect()
    }

    /// Changes the saved list of added folders and starts or stops listening
    /// right away. The change is made to the list in the file, so one that
    /// could not be read is never replaced.
    pub fn edit_extra_folders(
        &self,
        app: &AppHandle,
        change: impl FnOnce(&mut Vec<String>),
    ) -> Result<(), String> {
        let mut extra = Vec::new();
        crate::settings::save(app, |s| {
            change(&mut s.rename_folders);
            extra = s.rename_folders.clone();
        })?;
        if let Some(watcher) = self.watcher.get() {
            watcher.set_folders(&self.all_folders(&extra));
        }
        Ok(())
    }

    fn known(&self, id: &str) -> bool {
        KNOWN_EXTENSIONS.get().is_some_and(|k| k.contains(id))
    }

    pub(crate) fn can_route(&self, source: &str, target: &str) -> bool {
        let family = self.registry.resolve_family(source);
        // Write-only formats (PDF, AVIF) do not resolve to a family by name.
        if family != self.registry.resolve_family(target) && !self.writes(&family, target) {
            return false;
        }
        let Some(handler) = self.registry.get_handler(&family) else {
            return false;
        };
        let descriptors = handler.format_descriptors();
        let (Some(input), Some(output)) = (
            find_descriptor(descriptors, source),
            find_descriptor(descriptors, target),
        ) else {
            return false;
        };
        output.can_write
            && handler
                .capabilities()
                .iter()
                .any(|c| c.input.0 == input.id && c.outputs.iter().any(|o| o.0 == output.id))
    }

    /// Right-click menu: each format ZeroConverter reads (every spelling) and
    /// the formats it can become.
    pub fn menu_entries(&self) -> Vec<crate::context_menu::Entry> {
        let mut entries = Vec::new();
        for family in [AssetFamily::Image, AssetFamily::Audio, AssetFamily::Video] {
            let Some(handler) = self.registry.get_handler(&family) else {
                continue;
            };
            let descriptors = handler.format_descriptors();
            for source in descriptors.iter().filter(|d| d.can_read) {
                let mut targets: Vec<String> =
                    [AssetFamily::Image, AssetFamily::Audio, AssetFamily::Video]
                        .iter()
                        .filter_map(|f| self.registry.get_handler(f))
                        .flat_map(|h| h.format_descriptors().iter())
                        .filter(|t| {
                            t.can_write && t.canonical_extension != source.canonical_extension
                        })
                        .filter(|t| {
                            self.can_route(source.canonical_extension, t.canonical_extension)
                        })
                        .map(|t| t.canonical_extension.to_string())
                        .collect();
                targets.sort();
                targets.dedup();
                for ext in std::iter::once(source.canonical_extension)
                    .chain(source.aliases.iter().copied())
                {
                    entries.push((ext.to_string(), targets.clone()));
                }
            }
        }
        entries
    }

    /// Every extension a menu may sit on, for removing it.
    pub fn known_extensions(&self) -> Vec<String> {
        KNOWN_EXTENSIONS
            .get()
            .map(|k| k.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// From the right-click menu: convert a copy next to the file, keep the
    /// original. `photo.webp` already there → `photo (2).webp`.
    pub fn convert_copy(self: &Arc<Self>, app: &AppHandle, file: PathBuf, target: String) {
        let name = file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let target = crate::core::sniff::canonical_ext(&target);
        let Some(content) = crate::core::sniff::sniff_file(&file) else {
            notify(
                app,
                Tone::Failure,
                &tr("rename.cantConvert", &[]),
                &tr("rename.notReadable", &[("name", &name)]),
            );
            return;
        };
        if !self.can_route(content, &target) {
            notify(
                app,
                Tone::Warning,
                &tr("rename.cantConvert", &[]),
                &tr(
                    "rename.unsupported",
                    &[
                        ("source", &content.to_uppercase()),
                        ("target", &target.to_uppercase()),
                    ],
                ),
            );
            return;
        }
        let Some(admitted_id) = apply::capture_identity(&file) else {
            notify(
                app,
                Tone::Failure,
                &tr("rename.cantConvert", &[]),
                &tr("rename.notReadable", &[("name", &name)]),
            );
            return;
        };
        let job = Job {
            current: file.clone(),
            original: file.clone(),
            final_path: apply::free_name(&file.with_extension(&target)),
            source: self.canonical(content),
            target,
            keep_original: true,
            max_size: None,
            from_menu: true,
            renamed_at: None,
            admitted_id: Some(admitted_id),
        };
        let Some(claim) = self.claim(&job.current) else {
            return;
        };
        if large_input(&file).is_some() {
            self.ask(app, job, claim);
        } else {
            self.spawn(app.clone(), job, QuickOptions::default(), claim);
        }
    }

    /// Can any converter write this format?
    pub(crate) fn writable(&self, target: &str) -> bool {
        [AssetFamily::Image, AssetFamily::Audio, AssetFamily::Video]
            .iter()
            .any(|f| self.writes(f, target))
    }

    fn writes(&self, family: &AssetFamily, target: &str) -> bool {
        self.registry
            .get_handler(family)
            .and_then(|h| find_descriptor(h.format_descriptors(), target).map(|d| d.can_write))
            .unwrap_or(false)
    }
}

/// Whether a rename may go on to conversion: the switch is on and the event
/// passed the rename permission. A rename let through only because it moved a
/// watched folder just updates that folder's watch.
fn may_convert(enabled: bool, event: &watch::Rename) -> bool {
    enabled && !event.watch_only
}

/// A folder rename that is not carried out, as (title, body) catalog keys.
/// `Album.webp+`: the options window is for single files, so the folder
/// gets its name back and nothing is converted, instead of converting every
/// file with the standard settings without asking.
fn is_directory_rename_target(new_path: &Path) -> bool {
    new_path.is_dir()
        || (!new_path.is_file()
            && new_path
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase()
                .contains("\\$recycle.bin\\"))
}

fn folder_refusal(plan: &rule::FolderConvert) -> Option<(&'static str, &'static str)> {
    if plan.modifiers.ask_options {
        return Some(("rename.folderOptionsTitle", "rename.folderOptionsBody"));
    }
    if plan
        .settled_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(rule::is_reserved_dos_name)
    {
        return Some(("rename.cantConvert", "autoConvert.errSystemFolder"));
    }
    None
}

/// The job as the `+` window confirmed it. Pressing Convert is the consent
/// for a large file. The window started its longest side at the name's
/// `@N`; when it sends a resize choice, that choice is what runs (the user
/// may have changed or cleared the size), so `@N` no longer overrides it.
/// A window with no resize control leaves `@N` in force.
fn confirmed_job(mut job: Job, options: &mut QuickOptions) -> Job {
    options.0.insert("confirm_large".into(), true.into());
    if options.0.contains_key("resize_mode") {
        job.max_size = None;
    }
    job
}

/// Whether the original file stays on disk: setting XOR `&`.
fn keep_original_for(setting: bool, has_keep_mark: bool) -> bool {
    setting ^ has_keep_mark
}

fn success_card_body(keep_original: bool, done: &apply::Done) -> String {
    let bin = tr(
        if keep_original {
            "rename.keptOriginal"
        } else if done.original_recycled {
            "rename.inBin"
        } else {
            "rename.notBinned"
        },
        &[],
    );
    join_sentences(&[
        tr("rename.converted", &[("time", &took(done.elapsed))]),
        bin,
    ])
}

/// Runs on the watcher threads: only names ending in a format we know (or
/// that plus marks like `+`, `&`, `@1080`) go any further.
fn quick_filter(name: &str) -> bool {
    let (name, _) = rule::split_modifiers(name);
    let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    KNOWN_EXTENSIONS
        .get()
        .is_some_and(|k| k.contains(&ext.to_ascii_lowercase()))
}

/// Runs a job's conversion. A panic in it (a decoder giving up on a hostile
/// file) is a failure like any other: the file gets its name back when it
/// is still the file that was admitted, and the caller's card says so.
fn outcome_or_name_back(
    job: &Job,
    convert: impl FnOnce() -> Result<apply::Done, apply::Failure>,
) -> Result<apply::Done, apply::Failure> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(convert)).unwrap_or_else(|_| {
        Err(apply::Failure {
            error: AppError::Internal(
                "The conversion stopped on an unexpected error, often a damaged file. Nothing was converted.".into(),
            ),
            restored: give_name_back(job, false),
        })
    })
}

/// A parked job that will not run: its file gets the name it had before the
/// rename, when it is still the file that was admitted (after Explorer's
/// notice, as for any rename back). `announce` tells Explorer about it.
/// Menu copies never changed a name. Returns whether the name is back.
fn give_name_back(job: &Job, announce: bool) -> bool {
    if job.from_menu
        || !job
            .admitted_id
            .is_some_and(|fid| apply::matches_identity(&job.current, fid))
    {
        return false;
    }
    if let Some(at) = job.renamed_at {
        apply::wait_for_file_notice(&job.current, at);
    }
    let restored = apply::restore_verified(job);
    if restored && announce {
        shell_notice::file_restored(&job.current, &job.original);
    }
    restored
}

/// Puts back the name a file had before the rename when `now` is still the
/// same file. Without a known identity nothing is moved: two failed reads do
/// not show it is the same file (another program may have put its own file
/// there). Never overwrites a file that took `before` meanwhile; returns
/// whether `now` was actually moved back to `before`.
fn restore(
    now: &Path,
    before: &Path,
    event_at: std::time::Instant,
    id: Option<apply::FileIdentity>,
) -> bool {
    let matches_now = || id.is_some_and(|fid| apply::matches_identity(now, fid));
    if !matches_now() {
        return false;
    }
    if now != before {
        apply::wait_for_file_notice(now, event_at);
    }
    if !matches_now() {
        return false;
    }
    let ok = self_renames::rename_no_replace(now, before).is_ok();
    if ok {
        shell_notice::file_restored(now, before);
    }
    ok
}

fn folder_notice_wait(event_at: Instant, now: Instant) -> Option<Duration> {
    apply::remaining_wait(event_at, now, EXPLORER_RENAME_WAIT)
}

/// Renames a folder back, retrying while Explorer still holds it. Returns
/// where the folder is now, or `None` when the folder at `now` is no longer
/// the one that was renamed (swapped during the wait) or cannot be checked:
/// then nothing is moved, and nothing there may be scanned or watched.
fn rename_back(now: &Path, before: &Path, event_at: Instant) -> Option<PathBuf> {
    // Taken before the wait: the folder found afterwards must be this one.
    let id = crate::watch_folders::state::file_index_id(now)?;
    // Explorer must finish its own rename first, or it shows "The file or
    // folder does not exist". It says so with a shell notice; a rename made
    // elsewhere sends none. Time in the dispatch queue counts toward the wait.
    let started = Instant::now();
    let budget = folder_notice_wait(event_at, started);
    let heard = budget.is_some_and(|left| shell_notice::wait_for_folder_rename(now, left));
    if heard {
        // Explorer still looks at the new name once more right after its notice.
        std::thread::sleep(EXPLORER_SETTLE);
    }
    debug(&format!(
        "folder Explorer wait {now:?} budget={budget:?} heard={heard} elapsed={:?}",
        started.elapsed()
    ));
    let moving = Instant::now();
    let result = move_folder_back(now, before, id);
    debug(&format!(
        "folder move back {now:?} -> {result:?} elapsed={:?}",
        moving.elapsed()
    ));
    result
}

/// The moves of `rename_back`, each made only while the folder at `now` is
/// still the one with `id`; the folder it ends up at is checked again.
fn move_folder_back(now: &Path, before: &Path, id: (u32, u64)) -> Option<PathBuf> {
    let same = |p: &Path| crate::watch_folders::state::file_index_id(p) == Some(id);
    for attempt in 0..40 {
        if !same(now) {
            debug("folder at the new name is not the renamed one; left alone");
            return None;
        }
        match self_renames::rename_no_replace(now, before) {
            Ok(()) => {
                debug(&format!("folder renamed back (attempt {attempt})"));
                // Explorer overlooks a change on disk this soon after its own.
                shell_notice::folder_renamed(now, before);
                return same(before).then(|| before.to_path_buf());
            }
            // Something else has the old name: leave the folder as it is.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => break,
            Err(e) => {
                if attempt == 0 {
                    debug(&format!("folder rename back failed: {e}"));
                }
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
        }
    }
    debug("folder keeps its new name");
    same(now).then(|| now.to_path_buf())
}

/// Every file below `root`, skipping hidden and system entries
/// (ZeroConverter's own scratch folders among them, and files such as
/// Windows Media Player's hidden `Folder.jpg`) and engine or build folders.
/// Stops just past the folder limit.
fn folder_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let hidden = skipped_entry(&entry.file_name().to_string_lossy(), attributes(&entry));
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                if !hidden && !watch::skipped(&format!("\\{}\\", rel.display())) {
                    stack.push(path);
                }
            } else if kind.is_file() && !hidden {
                files.push(path);
                if files.len() > MAX_FOLDER_FILES {
                    return files;
                }
            }
        }
    }
    files
}

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

/// A folder conversion leaves out names starting with a dot and entries
/// Windows marks hidden or system.
fn skipped_entry(name: &str, attributes: u32) -> bool {
    name.starts_with('.') || attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

/// The entry's Windows attributes, from the directory listing (no extra open).
fn attributes(entry: &std::fs::DirEntry) -> u32 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        entry.metadata().map_or(0, |m| m.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = entry;
        0
    }
}

/// The files a folder conversion takes on, and the ones it leaves out.
#[derive(Default)]
struct FolderPlan {
    files: std::vec::IntoIter<PathBuf>,
    claimed: HashSet<String>,
    planning: Duration,
    /// The new name is taken (by a file, or by another file of the folder).
    taken: usize,
    /// Over 100 MB: converted one by one only.
    large: usize,
    /// Whether originals stay on disk (setting XOR `&`).
    keep: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderCounts {
    pub(crate) done: usize,
    pub(crate) failed: usize,
    pub(crate) not_binned: usize,
    pub(crate) stopped: usize,
    /// Left as they were because FFmpeg is not there yet.
    pub(crate) no_ffmpeg: usize,
    /// Left to another job that was converting the same file.
    pub(crate) busy: usize,
}

/// The conversion needs FFmpeg and it is not installed: the user is sent to
/// the download instead of being shown an error.
pub(crate) fn needs_ffmpeg(e: &AppError) -> bool {
    matches!(e, AppError::Execute(m) if m == crate::core::handlers::video::execute::FFMPEG_MISSING)
}

/// The card shown when a folder conversion ends.
pub(crate) fn folder_summary(
    c: &FolderCounts,
    large: usize,
    taken: usize,
    keep: bool,
    elapsed: std::time::Duration,
) -> (Tone, String) {
    let FolderCounts {
        done,
        failed,
        not_binned,
        stopped,
        no_ffmpeg,
        busy,
    } = *c;
    // A file another job had is skipped like one whose new name is taken.
    let taken = taken + busy;
    let n = |v: usize| v.to_string();
    let mut parts = vec![tr_n(
        "rename.folderConverted",
        done as u64,
        &[("time", &took(elapsed))],
    )];
    if done > 0 {
        if keep {
            parts.push(tr("rename.originalsKept", &[]));
        } else if not_binned == 0 {
            parts.push(tr("rename.originalsBin", &[]));
        }
        if !keep && not_binned > 0 {
            parts.push(tr_n("rename.notBinnedMany", not_binned as u64, &[]));
        }
    }
    if failed > 0 {
        parts.push(tr("rename.folderFailed", &[("count", &n(failed))]));
    }
    if stopped > 0 {
        parts.push(tr("rename.folderStopped", &[("count", &n(stopped))]));
    }
    if no_ffmpeg > 0 {
        parts.push(tr("rename.folderNoFfmpeg", &[("count", &n(no_ffmpeg))]));
    }
    if large > 0 {
        parts.push(tr("rename.folderLarge", &[("count", &n(large))]));
    }
    if taken > 0 {
        parts.push(tr("rename.folderTaken", &[("count", &n(taken))]));
    }
    let body = join_sentences(&parts);
    let tone = if failed > 0 || no_ffmpeg > 0 {
        Tone::Warning
    } else {
        Tone::Success
    };
    (tone, body)
}

fn took(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else {
        format!("{secs:.1} s")
    }
}

/// Retries transient read failures briefly (Explorer or antivirus may hold
/// the file right after a rename) without sleeping once reading succeeds.
fn retry_read<T, E>(
    attempts: usize,
    delay: std::time::Duration,
    mut read: impl FnMut() -> Result<T, E>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Option<T> {
    let attempts = attempts.max(1);
    for attempt in 0..attempts {
        if let Ok(value) = read() {
            return Some(value);
        }
        if attempt + 1 < attempts && !delay.is_zero() {
            sleep(delay);
        }
    }
    None
}

/// True only when nothing at all is at `path` now. A file that exists but
/// cannot be read (locked, no permission) is not gone.
fn is_gone(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

fn base_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn decision_notice(
    decision: &Decision,
    old: &Path,
    new: &Path,
    restored: bool,
) -> Option<(String, String)> {
    match decision {
        Decision::Unsupported { source, target } => {
            let body = if restored {
                tr(
                    "rename.unsupportedBack",
                    &[
                        ("source", &source.to_uppercase()),
                        ("target", &target.to_uppercase()),
                    ],
                )
            } else {
                join_sentences(&[
                    tr(
                        "rename.unsupported",
                        &[
                            ("source", &source.to_uppercase()),
                            ("target", &target.to_uppercase()),
                        ],
                    ),
                    tr("rename.stillNamed", &[("name", &base_name(new))]),
                ])
            };
            Some((tr("rename.cantConvert", &[]), body))
        }
        Decision::Unreadable => {
            let body = if restored {
                tr("rename.unreadableBack", &[("name", &base_name(old))])
            } else {
                join_sentences(&[
                    tr("rename.notReadable", &[("name", &base_name(new))]),
                    tr("rename.stillNamed", &[("name", &base_name(new))]),
                ])
            };
            Some((tr("rename.cantConvert", &[]), body))
        }
        Decision::Mismatch { expected, actual } => {
            let body = if restored {
                let name = base_name(old);
                let expected = expected.to_uppercase();
                match actual {
                    Some(actual) => tr(
                        "rename.mismatchBack",
                        &[
                            ("name", &name),
                            ("expected", &expected),
                            ("actual", &actual.to_uppercase()),
                            ("ext", &actual.to_ascii_lowercase()),
                        ],
                    ),
                    None => tr(
                        "rename.mismatchUnknownBack",
                        &[("name", &name), ("expected", &expected)],
                    ),
                }
            } else {
                join_sentences(&[
                    tr("rename.notReadable", &[("name", &base_name(new))]),
                    tr("rename.stillNamed", &[("name", &base_name(new))]),
                ])
            };
            Some((tr("rename.cantConvert", &[]), body))
        }
        Decision::FolderOnlyWatch => {
            let body = if restored {
                tr("autoConvert.bangFoldersBody", &[("name", &base_name(old))])
            } else {
                join_sentences(&[
                    tr("autoConvert.bangFoldersOnly", &[]),
                    tr("rename.stillNamed", &[("name", &base_name(new))]),
                ])
            };
            Some((tr("autoConvert.bangFoldersTitle", &[]), body))
        }
        Decision::Ignore | Decision::Restore | Decision::Convert { .. } => None,
    }
}

fn notify(app: &AppHandle, tone: Tone, title: &str, body: &str) {
    debug_args(format_args!("receipt requested tone={tone:?}"));
    crate::receipt::show(
        app,
        crate::receipt::Receipt {
            tone,
            title: title.into(),
            body: body.into(),
        },
    );
}

impl RenameConvert {
    /// Opens the `+` window for a parked job. When it cannot be opened (the
    /// main thread is gone, or WebView2 fails) no `Destroyed` event will
    /// ever cancel the job, so it is cancelled here: the file gets its name
    /// back and a card says so.
    fn open_quick_window(self: &Arc<Self>, app: &AppHandle, id: &str) {
        let label = format!("quick-{id}");
        let url = tauri::WebviewUrl::App(format!("index.html#/quick/{id}").into());
        let (this, owned) = (Arc::clone(self), id.to_string());
        let builder_app = app.clone();
        let queued = app.run_on_main_thread(move || {
            if this.quitting.load(Ordering::SeqCst)
                || !this
                    .waiting
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .front()
                    .is_some_and(|request| request.id == owned && request.parked.is_some())
            {
                return;
            }
            if let Err(e) = build_quick_window(&builder_app, label, url) {
                debug(&format!("options window: {e}"));
                this.quick_window_failed(&builder_app, &owned);
            }
        });
        if queued.is_err() {
            self.quick_window_failed(app, id);
        }
    }
}

fn build_quick_window(
    app: &AppHandle,
    label: String,
    url: tauri::WebviewUrl,
) -> tauri::Result<tauri::WebviewWindow> {
    tauri::WebviewWindowBuilder::new(app, label, url)
        .title("ZeroConverter")
        // The page then fits the height to its options (QuickConvert).
        .inner_size(380.0, 340.0)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        // In the taskbar and Alt+Tab, so a window that lost focus can
        // be found again; the file waits under its `+` name until then.
        .skip_taskbar(false)
        .center()
        .focused(true)
        .build()
}

fn format_debug_line(elapsed: std::time::Duration, msg: impl std::fmt::Display) -> String {
    format!("[{:>8.3}s] [rename-convert] {msg}", elapsed.as_secs_f64())
}

/// Diagnostics, only when ZC_DEBUG_RENAME is set.
pub fn debug(msg: &str) {
    debug_args(format_args!("{msg}"));
}

// Correlate interleaved worker stages without assigning IDs to files.
fn debug_args(msg: std::fmt::Arguments<'_>) {
    if std::env::var_os("ZC_DEBUG_RENAME").is_some() {
        use std::io::Write;
        let start = DEBUG_START.get_or_init(std::time::Instant::now);
        let worker = std::thread::current().id();
        let line = format_debug_line(start.elapsed(), format_args!("[{worker:?}] {msg}"));
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

/// Lets the main window's settings read the state.
pub fn state(app: &AppHandle) -> Arc<RenameConvert> {
    app.state::<Arc<RenameConvert>>().inner().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_notice_wait_counts_time_in_the_dispatch_queue() {
        let at = Instant::now();
        assert_eq!(folder_notice_wait(at, at), Some(EXPLORER_RENAME_WAIT));
        assert_eq!(
            folder_notice_wait(at, at + Duration::from_secs(1)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(folder_notice_wait(at, at + EXPLORER_RENAME_WAIT), None);
        assert_eq!(folder_notice_wait(at, at + Duration::from_secs(2)), None);
    }

    /// A file another program holds open (moves allowed, reads denied) has no
    /// identity: it must keep the new name rather than take the old one.
    #[cfg(windows)]
    #[test]
    fn an_unreadable_file_is_not_given_the_old_name() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("photo.png");
        let now = dir.path().join("photo.webp");
        std::fs::write(&now, b"someone else's file").unwrap();
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(&now)
            .unwrap();
        assert!(apply::capture_identity(&now).is_none());
        let long_ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(!restore(&now, &before, long_ago, None));
        assert!(now.exists() && !before.exists());
    }

    /// A folder put in place of the renamed one (during Explorer's wait) is
    /// neither renamed back nor handed on for scanning.
    #[cfg(windows)]
    #[test]
    fn a_folder_swapped_during_the_wait_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("Holiday");
        let now = dir.path().join("Holiday.webp");
        std::fs::create_dir(&now).unwrap();
        let id = crate::watch_folders::state::file_index_id(&now).unwrap();
        // The swap: the renamed folder goes elsewhere, another takes its name.
        std::fs::rename(&now, dir.path().join("moved")).unwrap();
        std::fs::create_dir(&now).unwrap();
        assert_eq!(move_folder_back(&now, &before, id), None);
        assert!(now.exists() && !before.exists());
        // The renamed folder itself still goes back.
        let id = crate::watch_folders::state::file_index_id(&now).unwrap();
        assert_eq!(move_folder_back(&now, &before, id), Some(before.clone()));
        assert!(before.exists() && !now.exists());
    }

    #[test]
    fn a_watched_folder_move_alone_does_not_convert() {
        let event = |watch_only| watch::Rename {
            old: PathBuf::from("D:\\Assets"),
            new: PathBuf::from("D:\\Assets.jpg"),
            at: std::time::Instant::now(),
            watch_only,
        };
        assert!(!may_convert(true, &event(true)));
        assert!(may_convert(true, &event(false)));
        assert!(!may_convert(false, &event(false)));
    }

    #[test]
    fn keeping_a_png_suppresses_only_its_own_move_once() {
        let at = Instant::now();
        let png = Path::new("a.png");
        let webp = Path::new("a.webp");
        let known = |id: &str| matches!(id, "png" | "webp" | "dds");
        let mut moves = self_renames::SelfRenames::default();
        moves.record(webp, png, at);

        // A collision name can also be a deliberate conversion. The watcher
        // supplies the same paths and content either way, with no undo flag.
        let numbered = Path::new("a (2).png");
        assert!(!moves.take(webp, numbered, at));
        assert!(moves.take(webp, png, at));
        for (old, new, content, expected) in [
            (webp, numbered, "webp", "png"),
            (webp, png, "webp", "png"),
            (png, Path::new("a.dds"), "png", "dds"),
        ] {
            assert!(!moves.take(old, new, at));
            assert!(rule::may_need_sniff(old, new, known));
            let decision =
                rule::decide(old, new, rule::Content::Known(content), known, |_, _| true);
            assert!(matches!(decision, Decision::Convert { target, .. } if target == expected));
        }
    }

    #[test]
    fn two_successes_at_the_burst_boundary_get_separate_cards() {
        let at = Instant::now();
        for (ms, expected) in [(1999, BurstStep::StartSummary), (2000, BurstStep::Show)] {
            let mut burst = Burst::default();
            assert_eq!(burst_step(&mut burst, at), BurstStep::Show);
            assert_eq!(
                burst_step(&mut burst, at + Duration::from_millis(ms)),
                expected
            );
        }
    }

    #[test]
    fn a_burst_shows_the_first_card_and_counts_the_rest() {
        let t0 = std::time::Instant::now();
        let mut b = Burst::default();
        assert_eq!(burst_step(&mut b, t0), BurstStep::Show);
        let ms = std::time::Duration::from_millis;
        assert_eq!(burst_step(&mut b, t0 + ms(100)), BurstStep::StartSummary);
        for i in 2..300u64 {
            assert_eq!(burst_step(&mut b, t0 + ms(100 + i)), BurstStep::Count);
        }
        assert_eq!(b.more, 299);
        // The summary thread takes the count and clears the flag.
        b.card_pending = false;
        b.more = 0;
        // A rename long after the burst is on its own again.
        assert_eq!(burst_step(&mut b, t0 + ms(10_000)), BurstStep::Show);
        // Two renames far apart are each shown.
        assert_eq!(burst_step(&mut b, t0 + ms(20_000)), BurstStep::Show);
    }

    #[test]
    fn only_a_missing_path_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("b.png");
        assert!(is_gone(&file));
        std::fs::write(&file, b"x").unwrap();
        assert!(!is_gone(&file));
        assert!(!is_gone(dir.path()));
    }

    #[test]
    fn debug_line_prefixes_elapsed_time() {
        assert_eq!(
            format_debug_line(std::time::Duration::from_millis(12_345), "step"),
            "[  12.345s] [rename-convert] step"
        );
        assert_eq!(
            format_debug_line(std::time::Duration::from_millis(5), "start"),
            "[   0.005s] [rename-convert] start"
        );
    }

    #[test]
    fn slots_let_a_few_through_and_give_up_on_request() {
        let slots = Slots::new(2);
        let a = slots.take(|| false);
        let b = slots.take(|| false);
        assert!(a.is_some() && b.is_some());
        assert!(slots.take(|| true).is_none(), "full: gives up");
        drop(a);
        assert!(slots.take(|| true).is_some(), "freed: taken");
    }

    /// `Holiday` → `Holiday.webp` where every file that can convert does: the
    /// card is a success, and two files wanting the same new name (`a.png`,
    /// `a.jpg`) count as skipped, not as a failure (they once showed a
    /// warning card although nothing went wrong).
    #[test]
    fn missing_ffmpeg_points_to_the_download_not_a_failure() {
        use crate::core::handlers::video::execute::FFMPEG_MISSING;
        // The text is checked in English, whatever language this PC runs.
        crate::i18n::set("en");
        assert!(needs_ffmpeg(&AppError::Execute(FFMPEG_MISSING.into())));
        assert!(!needs_ffmpeg(&AppError::Execute("decoder error".into())));
        let counts = FolderCounts {
            done: 2,
            no_ffmpeg: 1,
            ..Default::default()
        };
        let (tone, body) = folder_summary(&counts, 0, 0, false, std::time::Duration::ZERO);
        assert_eq!(tone, Tone::Warning);
        assert!(body.contains("need FFmpeg"), "{body}");
        assert!(!body.contains("could not be converted"), "{body}");
    }

    #[test]
    fn folder_checks_the_limit_before_planning_one_job_at_a_time() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let plan = rule::FolderConvert {
            target: "webp".into(),
            modifiers: rule::Modifiers::default(),
            settled_path: dir.path().to_owned(),
        };
        for name in ["a.png", "b.png"] {
            image::RgbImage::new(8, 8)
                .save(dir.path().join(name))
                .unwrap();
        }
        let mut batch = rc.plan_folder(dir.path(), &plan).unwrap();
        let first = rc.next_folder_job(&mut batch, &plan).unwrap();
        assert_eq!(batch.files.len(), 1);
        assert_eq!(batch.claimed.len(), 1);
        assert!(first.admitted_id.is_some());
        assert_eq!(first.keep_original, batch.keep);
        for n in 2..=MAX_FOLDER_FILES {
            std::fs::File::create(dir.path().join(n.to_string())).unwrap();
        }
        assert!(rc.plan_folder(dir.path(), &plan).is_none());
    }

    #[test]
    fn a_folder_that_converts_fully_reports_success() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let picture = |name: &str, format: image::ImageFormat| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            image::RgbImage::from_pixel(16, 8, image::Rgb([10, 120, 200]))
                .save_with_format(&path, format)
                .unwrap();
        };
        picture("a.png", image::ImageFormat::Png);
        picture("a.jpg", image::ImageFormat::Jpeg);
        picture("b.png", image::ImageFormat::Png);
        picture("sub/c.jpg", image::ImageFormat::Jpeg);
        picture("d.png", image::ImageFormat::Png);
        picture("d.webp", image::ImageFormat::WebP);
        std::fs::write(root.join("notes.txt"), b"not a picture").unwrap();

        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let plan = rule::FolderConvert {
            target: "webp".into(),
            modifiers: rule::Modifiers::default(),
            settled_path: dir.path().to_path_buf(),
        };
        let mut batch = rc.plan_folder(root, &plan).unwrap();
        let counts = rc.run_folder(&mut batch, &plan, Instant::now());
        let FolderPlan {
            taken, large, keep, ..
        } = batch;
        assert_eq!((taken, large, keep), (2, 0, false));
        assert_eq!(
            counts,
            FolderCounts {
                done: 3,
                ..Default::default()
            }
        );
        let (tone, body) = folder_summary(&counts, large, taken, keep, std::time::Duration::ZERO);
        assert_eq!(tone, Tone::Success, "{body}");
        for name in ["a.webp", "b.webp", "sub/c.webp", "d.webp"] {
            assert_eq!(
                crate::core::sniff::sniff_file(&root.join(name)),
                Some("webp"),
                "{name}"
            );
        }
        // No scratch folder is left behind.
        assert!(std::fs::read_dir(root).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".zc-")));
    }

    #[test]
    fn folder_files_skips_hidden_and_engine_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for p in [
            "a.png",
            "sub/b.png",
            ".zc-123/c.png",
            "Game/Library/d.png",
            ".hidden.png",
        ] {
            let path = root.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let mut names: Vec<String> = folder_files(root)
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        names.sort();
        assert_eq!(names, ["a.png", "sub/b.png"]);
    }

    #[test]
    fn hidden_and_system_entries_are_skipped() {
        assert!(!skipped_entry("a.png", 0));
        assert!(!skipped_entry("a.png", 0x20), "archive is an ordinary file");
        assert!(
            !skipped_entry("a.png", 0x1),
            "read-only is an ordinary file"
        );
        assert!(skipped_entry(".zc-123", 0));
        assert!(skipped_entry("Folder.jpg", FILE_ATTRIBUTE_HIDDEN));
        assert!(skipped_entry(
            "AlbumArtSmall.jpg",
            FILE_ATTRIBUTE_HIDDEN | 0x20
        ));
        assert!(skipped_entry("desktop.ini", FILE_ATTRIBUTE_SYSTEM));
    }

    /// Hidden and system files and folders stay out of a folder conversion
    /// (Windows only: the attributes do not exist elsewhere).
    #[cfg(windows)]
    #[test]
    fn folder_files_skips_hidden_and_system_entries() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for p in ["a.png", "Folder.jpg", "desktop.ini", "Secret/b.png"] {
            let path = root.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let set = |p: &str, attrs: u32| {
            let wide: Vec<u16> = root
                .join(p)
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: `wide` is a NUL-terminated path that outlives the call.
            assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attrs) }, 0);
        };
        set("Folder.jpg", FILE_ATTRIBUTE_HIDDEN);
        set("desktop.ini", FILE_ATTRIBUTE_SYSTEM);
        set("Secret", FILE_ATTRIBUTE_HIDDEN);
        let names: Vec<_> = folder_files(root)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.png"]);
    }

    #[test]
    fn keep_original_xor_covers_all_four_states() {
        assert!(!keep_original_for(false, false));
        assert!(keep_original_for(false, true));
        assert!(keep_original_for(true, false));
        assert!(!keep_original_for(true, true));
    }

    #[test]
    fn keep_original_setting_applies_xor_to_rename_jobs_and_success_card() {
        crate::i18n::set("en");
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));

        for (setting, has_keep_mark, expected_keep) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            rc.keep_original.store(setting, Ordering::Relaxed);
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("photo.png");
            let new = dir.path().join(if has_keep_mark {
                "photo.webp&"
            } else {
                "photo.webp"
            });
            image::RgbaImage::from_pixel(16, 8, image::Rgba([10, 120, 200, 255]))
                .save_with_format(&new, image::ImageFormat::Png)
                .unwrap();

            let Decision::Convert {
                source,
                target,
                modifiers,
                final_path,
            } = rule::decide(
                &old,
                &new,
                crate::core::sniff::sniff_file(&new)
                    .map_or(rule::Content::Unknown, rule::Content::Known),
                |id| rc.known(id),
                |s, t| rc.can_route(s, t),
            )
            else {
                panic!("expected Decision::Convert for setting={setting}, &={has_keep_mark}");
            };

            let job = rc.build_rename_job(
                &old,
                &new,
                &source,
                target,
                modifiers,
                &final_path,
                None,
                apply::capture_identity(&new),
            );
            assert_eq!(
                job.keep_original, expected_keep,
                "setting={setting}, &={has_keep_mark}"
            );
            let done = apply::run(&job, &rc.registry, &QuickOptions::default()).unwrap();
            assert_eq!(old.exists(), expected_keep);
            assert_eq!(
                done.kept_original.as_deref(),
                expected_keep.then_some(old.as_path())
            );
            assert!(dir.path().join("photo.webp").exists());
            let body = success_card_body(job.keep_original, &done);
            if expected_keep {
                assert!(body.contains("Original kept."), "{body}");
            } else {
                assert!(body.contains("Original is in the Recycle Bin."), "{body}");
            }
        }

        // Same-format resize with setting ON keeps the original under its name
        // and places the resized output at a free name unless `&` flips it.
        rc.keep_original.store(true, Ordering::Relaxed);
        for (has_keep_mark, expected_keep) in [(false, true), (true, false)] {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("photo.png");
            let new = dir.path().join(if has_keep_mark {
                "photo.png@16&"
            } else {
                "photo.png@16"
            });
            image::RgbaImage::from_pixel(32, 16, image::Rgba([10, 120, 200, 255]))
                .save_with_format(&new, image::ImageFormat::Png)
                .unwrap();

            let Decision::Convert {
                source,
                target,
                modifiers,
                final_path,
            } = rule::decide(
                &old,
                &new,
                crate::core::sniff::sniff_file(&new)
                    .map_or(rule::Content::Unknown, rule::Content::Known),
                |id| rc.known(id),
                |s, t| rc.can_route(s, t),
            )
            else {
                panic!("expected Decision::Convert for same-format resize");
            };

            let job = rc.build_rename_job(
                &old,
                &new,
                &source,
                target,
                modifiers,
                &final_path,
                None,
                apply::capture_identity(&new),
            );
            assert_eq!(job.keep_original, expected_keep);
            let done = apply::run(&job, &rc.registry, &QuickOptions::default()).unwrap();
            if expected_keep {
                assert_ne!(done.final_path, old);
                assert_eq!(image::image_dimensions(&old).unwrap(), (32, 16));
                assert_eq!(image::image_dimensions(&done.final_path).unwrap(), (16, 8));
            } else {
                assert_eq!(done.final_path, old);
                assert_eq!(image::image_dimensions(&old).unwrap(), (16, 8));
            }
        }
    }

    #[test]
    fn keep_original_setting_applies_xor_to_folder_conversions() {
        crate::i18n::set("en");
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));

        for (setting, has_keep_mark, expected_keep) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            rc.keep_original.store(setting, Ordering::Relaxed);
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("Holiday");
            std::fs::create_dir(&folder).unwrap();
            let src_img = folder.join("a.png");
            image::RgbImage::from_pixel(16, 8, image::Rgb([10, 120, 200]))
                .save_with_format(&src_img, image::ImageFormat::Png)
                .unwrap();

            let renamed = dir.path().join(if has_keep_mark {
                "Holiday.webp&"
            } else {
                "Holiday.webp"
            });
            let plan =
                rule::decide_folder(&folder, &renamed, |id| rc.writable(id)).expect("folder plan");
            let mut batch = rc.plan_folder(&folder, &plan).unwrap();
            assert_eq!(batch.keep, expected_keep);
            assert_eq!(batch.files.len(), 1);
            let counts = rc.run_folder(&mut batch, &plan, Instant::now());
            let FolderPlan {
                taken, large, keep, ..
            } = batch;
            assert_eq!(counts.done, 1);
            assert_eq!(src_img.exists(), expected_keep);
            assert!(folder.join("a.webp").exists());
            let (tone, body) =
                folder_summary(&counts, large, taken, keep, std::time::Duration::ZERO);
            assert_eq!(tone, Tone::Success, "{body}");
            if expected_keep {
                assert!(body.contains("Originals kept."), "{body}");
            } else {
                assert!(body.contains("Originals are in the Recycle Bin."), "{body}");
            }
        }
    }

    #[test]
    fn retry_read_stops_immediately_on_success_and_bounds_retries() {
        let delay = std::time::Duration::from_millis(50);

        // Immediate Ok(None) (readable, unrecognised bytes) does not retry or sleep.
        let mut reads = 0;
        let mut sleeps = 0;
        let out = retry_read(
            SNIFF_ATTEMPTS,
            delay,
            || -> Result<Option<&'static str>, ()> {
                reads += 1;
                Ok(None)
            },
            |_| sleeps += 1,
        );
        assert_eq!(out, Some(None));
        assert_eq!((reads, sleeps), (1, 0));

        // Transient read errors succeed on attempt 3 after 2 sleeps.
        let mut reads = 0;
        let mut sleeps = Vec::new();
        let out = retry_read(
            SNIFF_ATTEMPTS,
            delay,
            || -> Result<Option<&'static str>, ()> {
                reads += 1;
                if reads < 3 {
                    Err(())
                } else {
                    Ok(Some("m4a"))
                }
            },
            |d| sleeps.push(d),
        );
        assert_eq!(out, Some(Some("m4a")));
        assert_eq!(reads, 3);
        assert_eq!(sleeps, vec![delay, delay]);

        // Persistent read errors give up after SNIFF_ATTEMPTS without a trailing sleep.
        let mut reads = 0;
        let mut sleeps = Vec::new();
        let out = retry_read(
            SNIFF_ATTEMPTS,
            delay,
            || -> Result<Option<&'static str>, ()> {
                reads += 1;
                Err(())
            },
            |d| sleeps.push(d),
        );
        assert_eq!(out, None);
        assert_eq!(reads, SNIFF_ATTEMPTS);
        assert_eq!(sleeps.len(), SNIFF_ATTEMPTS - 1);
        assert_eq!(
            sleeps.into_iter().sum::<std::time::Duration>(),
            std::time::Duration::from_millis(300)
        );
    }

    #[test]
    fn warning_cards_explain_unreadable_and_mismatched_renames() {
        crate::i18n::set("en");
        let old = Path::new("C:/Music/song.m4a");
        let new = Path::new("C:/Music/song.mp3");

        assert_eq!(
            decision_notice(&Decision::Unreadable, old, new, true),
            Some((
                "Can't convert this one".into(),
                "Couldn't read song.m4a. It may be in use by another program or not downloaded from the cloud yet. The name was put back.".into(),
            ))
        );
        assert_eq!(
            decision_notice(
                &Decision::Mismatch {
                    expected: "m4a".into(),
                    actual: Some("webm".into()),
                },
                old,
                new,
                true,
            ),
            Some((
                "Can't convert this one".into(),
                "song.m4a isn't really a M4A file (it looks like WEBM). Rename it to .webm first, or convert it from the app window. The name was put back.".into(),
            ))
        );
        assert_eq!(
            decision_notice(
                &Decision::Mismatch {
                    expected: "m4a".into(),
                    actual: None,
                },
                old,
                new,
                true,
            ),
            Some((
                "Can't convert this one".into(),
                "song.m4a isn't really a M4A file. The name was put back.".into(),
            ))
        );
        // When restoration could not happen (e.g. old name taken), never claim the name went back.
        let (_, not_restored) = decision_notice(&Decision::Unreadable, old, new, false).unwrap();
        assert!(!not_restored.contains("put back"), "{not_restored}");
        assert!(not_restored.contains("song.mp3"), "{not_restored}");
    }

    #[test]
    fn quick_cancel_leaves_substitute_file_untouched() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("photo.png");
        let cur = dir.path().join("photo.webp+");
        std::fs::write(&cur, b"\x89PNG\r\n\x1a\nfirst").unwrap();
        let admitted = apply::capture_identity(&cur);

        std::fs::remove_file(&cur).unwrap();
        std::fs::write(&cur, b"foreign replacement").unwrap();

        let job = rc.build_rename_job(
            &old,
            &cur,
            "png",
            "webp".into(),
            rule::Modifiers {
                ask_options: true,
                ..Default::default()
            },
            &dir.path().join("photo.webp"),
            None,
            admitted,
        );
        let claim = rc.claim(&cur).unwrap();
        let (id, _) = rc.park(job, claim).ok().unwrap();

        rc.quick_cancel(&id);
        assert_eq!(std::fs::read(&cur).unwrap(), b"foreign replacement");
        assert!(!old.exists());
        assert!(rc.in_flight.lock().unwrap().is_empty());
    }

    #[test]
    fn claim_normalizes_casing_slashes_and_verbatim_prefix() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let first = rc.claim(Path::new(r"\\?\C:\Drop\Photo.PNG")).expect("free");
        assert!(
            rc.claim(Path::new("c:/drop/photo.png")).is_none(),
            "same Windows file under normalized spelling must be claimed"
        );
        drop(first);
        assert!(rc.claim(Path::new("c:/drop/photo.png")).is_some());
    }

    #[test]
    fn reserved_dos_folder_and_file_bang_have_clear_refusal_cards() {
        crate::i18n::set("en");
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let plan = rule::decide_folder(
            Path::new("C:/a/New folder"),
            Path::new("C:/a/CON.webp!"),
            |id| rc.writable(id),
        )
        .expect("parsed plan");
        assert!(
            folder_refusal(&plan).is_some(),
            "CON folder must be refused"
        );

        let (title, body) = decision_notice(
            &Decision::FolderOnlyWatch,
            Path::new("C:/a/photo.png"),
            Path::new("C:/a/photo.webp!"),
            true,
        )
        .expect("file bang card");
        assert!(!title.is_empty() && !title.contains("{{"));
        assert!(body.contains("photo.png"), "{body}");
    }

    /// A `photo.png` → `photo.webp+` job, admitted (identity taken).
    fn plus_job(rc: &RenameConvert, dir: &Path) -> Job {
        let old = dir.join("photo.png");
        let cur = dir.join("photo.webp+");
        std::fs::write(&cur, b"\x89PNG\r\n\x1a\nfirst").unwrap();
        rc.build_rename_job(
            &old,
            &cur,
            "png",
            "webp".into(),
            rule::Modifiers {
                ask_options: true,
                ..Default::default()
            },
            &dir.join("photo.webp"),
            None,
            apply::capture_identity(&cur),
        )
    }

    #[test]
    fn one_job_per_file_and_the_claim_goes_with_the_job() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let path = Path::new("/x/a.webp");
        let first = rc.claim(path).expect("free");
        assert!(rc.claim(path).is_none(), "taken by the first job");
        drop(first);
        assert!(rc.claim(path).is_some(), "given back when dropped");
        assert!(rc.in_flight.lock().unwrap().is_empty());
    }

    #[test]
    fn admission_is_refused_once_quitting() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        rc.shut_down(std::time::Duration::ZERO);
        assert!(rc.claim(Path::new("/x/a.webp")).is_none());
        // An update that failed to install opens admission again.
        rc.resume();
        assert!(rc.claim(Path::new("/x/a.webp")).is_some());
    }

    /// Claimed before Quit, parked after `shut_down` drained the waiting
    /// list: the park is refused and the claim comes back, instead of a job
    /// nobody will ever restore.
    #[test]
    fn a_job_parked_after_the_drain_is_not_left_waiting() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let job = plus_job(&rc, dir.path());
        let claim = rc.claim(&job.current).unwrap();
        rc.shut_down(std::time::Duration::ZERO);
        let (job, claim) = rc.park(job, claim).expect_err("refused while quitting");
        assert!(rc.waiting.lock().unwrap().is_empty());
        drop(claim);
        assert!(rc.in_flight.lock().unwrap().is_empty());
        drop(job);
    }

    #[test]
    fn bulk_options_are_bounded_and_only_the_front_can_answer() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for i in 0..=MAX_QUICK_REQUESTS {
            let folder = dir.path().join(i.to_string());
            std::fs::create_dir(&folder).unwrap();
            let job = plus_job(&rc, &folder);
            let claim = rc.claim(&job.current).unwrap();
            match rc.park(job, claim) {
                Ok((id, open)) => {
                    assert_eq!(open, i == 0);
                    ids.push(id);
                }
                Err((job, _claim)) => {
                    assert!(give_name_back(&job, false));
                    assert!(job.original.exists());
                }
            }
        }
        assert_eq!(ids.len(), MAX_QUICK_REQUESTS);
        assert!(rc.quick_info(&ids[0]).is_some());
        assert!(rc.quick_info(&ids[1]).is_none());
        rc.quick_cancel(&ids[1]);
        rc.quick_cancel(&ids[0]);
        assert!(rc.quick_info(&ids[1]).is_none());
        assert_eq!(rc.advance_quick(&ids[0]).as_ref(), Some(&ids[1]));
        assert!(rc.advance_quick(&ids[0]).is_none());
        assert!(rc.quick_info(&ids[1]).is_some());
        rc.shut_down(std::time::Duration::ZERO);
        assert!(rc.in_flight.lock().unwrap().is_empty());
    }

    #[test]
    fn shut_down_gives_parked_files_their_names_back() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let job = plus_job(&rc, dir.path());
        let (cur, old) = (job.current.clone(), job.original.clone());
        let claim = rc.claim(&cur).unwrap();
        rc.park(job, claim).ok().unwrap();
        rc.shut_down(std::time::Duration::ZERO);
        assert!(old.exists() && !cur.exists());
        assert!(rc.waiting.lock().unwrap().is_empty());
        assert!(rc.in_flight.lock().unwrap().is_empty());
    }

    /// The `+` window could not be built: nothing would ever cancel the
    /// job, so the failure does, and the file is back under its name.
    #[test]
    fn a_failed_window_gives_the_file_its_name_back() {
        crate::i18n::set("en");
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let job = plus_job(&rc, dir.path());
        let (cur, old) = (job.current.clone(), job.original.clone());
        let claim = rc.claim(&cur).unwrap();
        let (id, _) = rc.park(job, claim).ok().unwrap();

        let (title, body) = rc.window_failed_card(&id).expect("a card");
        assert_eq!(title, "Conversion failed");
        assert!(body.contains("photo.png"), "{body}");
        assert!(body.contains("The name was changed back."), "{body}");
        assert!(rc.advance_quick(&id).is_none());
        assert!(old.exists() && !cur.exists());
        assert!(rc.waiting.lock().unwrap().is_empty());
        assert!(rc.in_flight.lock().unwrap().is_empty());
        assert!(rc.window_failed_card(&id).is_none(), "only once");
    }

    /// A park racing Quit on another thread: every round ends (no lock-order
    /// deadlock) with nothing parked and nothing claimed.
    #[test]
    fn park_racing_shut_down_never_deadlocks_or_leaks() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let job = Job {
            current: PathBuf::from("/nowhere/a.webp+"),
            original: PathBuf::from("/nowhere/a.png"),
            final_path: PathBuf::from("/nowhere/a.webp"),
            source: "png".into(),
            target: "webp".into(),
            keep_original: false,
            max_size: None,
            from_menu: false,
            renamed_at: None,
            admitted_id: None,
        };
        for round in 0..1_000 {
            rc.resume();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let parker = {
                let (rc, job, done) = (Arc::clone(&rc), job.clone(), done_tx.clone());
                std::thread::spawn(move || {
                    if let Some(claim) = rc.claim(&job.current) {
                        if let Err(refused) = rc.park(job, claim) {
                            drop(refused);
                        }
                    }
                    let _ = done.send(());
                })
            };
            let quitter = {
                let rc = Arc::clone(&rc);
                std::thread::spawn(move || {
                    rc.shut_down(std::time::Duration::ZERO);
                    let _ = done_tx.send(());
                })
            };
            for _ in 0..2 {
                done_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap_or_else(|_| panic!("round {round} did not finish"));
            }
            parker.join().unwrap();
            quitter.join().unwrap();
            // Parked before the drain (drained) or refused after it.
            assert!(rc.waiting.lock().unwrap().is_empty(), "round {round}");
            assert!(rc.in_flight.lock().unwrap().is_empty(), "round {round}");
        }
    }

    /// Jobs still waiting for a worker when the app quits do not start:
    /// their files get their names back and their claims go.
    #[test]
    fn queued_jobs_get_their_names_back_on_shutdown() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let job = plus_job(&rc, dir.path());
        let (cur, old) = (job.current.clone(), job.original.clone());
        let claim = rc.claim(&cur).unwrap();
        let run: queue::Run<Queued> = Arc::new(|_| panic!("must not run"));
        // No worker starts, so the job stays queued.
        let hold = |_: Box<dyn FnOnce() + Send>| Ok(());
        let queued = Queued {
            job,
            options: QuickOptions::default(),
            claim,
        };
        assert!(rc.queue.push(queued, &run, &hold).is_ok());
        rc.shut_down(std::time::Duration::ZERO);
        assert!(old.exists() && !cur.exists());
        assert!(rc.in_flight.lock().unwrap().is_empty());
        assert!(rc.queue.drain().is_empty());
    }

    /// A conversion that panics fails like any other: the file gets its
    /// name back (it is still the admitted file) and the error is typed.
    #[test]
    fn a_panicking_conversion_gives_the_name_back() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let job = plus_job(&rc, dir.path());
        let (cur, old) = (job.current.clone(), job.original.clone());
        let result = outcome_or_name_back(&job, || panic!("a decoder gave up"));
        let Err(failure) = result else {
            panic!("a panicking conversion must fail")
        };
        assert!(matches!(failure.error, AppError::Internal(_)));
        assert!(failure.restored);
        assert!(old.exists() && !cur.exists());
    }

    #[test]
    fn quick_info_reports_the_size_mark() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let mut job = plus_job(&rc, dir.path());
        job.max_size = Some(128);
        let claim = rc.claim(&job.current).unwrap();
        let (id, _) = rc.park(job, claim).ok().unwrap();
        let info = rc.quick_info(&id).unwrap();
        assert_eq!(info.max_size, Some(128));
        assert_eq!(serde_json::to_value(&info).unwrap()["max_size"], 128);
        rc.quick_cancel(&id);
    }

    /// A 1024 px picture renamed `photo.webp@128+`: the window starts at 128,
    /// the user types 512, and 512 is what comes out.
    fn window_job(dir: &Path) -> (Job, PathBuf) {
        let current = dir.join("photo.webp@128+");
        image::RgbaImage::from_pixel(1024, 512, image::Rgba([10, 120, 200, 255]))
            .save_with_format(&current, image::ImageFormat::Png)
            .unwrap();
        let final_path = dir.join("photo.webp");
        let job = Job {
            current,
            original: dir.join("photo.png"),
            final_path: final_path.clone(),
            source: "png".into(),
            target: "webp".into(),
            keep_original: false,
            max_size: Some(128),
            from_menu: false,
            renamed_at: None,
            admitted_id: None,
        };
        (job, final_path)
    }

    #[test]
    fn window_size_wins_over_the_name_mark() {
        let registry = ConverterRegistry::standard();
        let dir = tempfile::tempdir().unwrap();
        let (job, out) = window_job(dir.path());
        let mut options = QuickOptions::default();
        options.0.insert("resize_mode".into(), "fit_box".into());
        options.0.insert("resize_width".into(), 512.into());
        options.0.insert("resize_height".into(), 512.into());
        let job = confirmed_job(job, &mut options);
        assert_eq!(options.0["confirm_large"], true);
        apply::run(&job, &registry, &options).unwrap();
        assert_eq!(image::image_dimensions(&out).unwrap(), (512, 256));
    }

    #[test]
    fn size_mark_stays_when_the_window_has_no_resize() {
        let registry = ConverterRegistry::standard();
        let dir = tempfile::tempdir().unwrap();
        let (job, out) = window_job(dir.path());
        let mut options = QuickOptions(serde_json::Map::new());
        options.0.insert("quality".into(), 80.into());
        let job = confirmed_job(job, &mut options);
        assert_eq!(job.max_size, Some(128));
        apply::run(&job, &registry, &options).unwrap();
        assert_eq!(image::image_dimensions(&out).unwrap(), (128, 64));
    }

    #[test]
    fn folder_with_options_mark_is_refused() {
        crate::i18n::set("en");
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let old = Path::new("/p/Holiday");
        let plan = |new: &str| {
            rule::decide_folder(old, &Path::new("/p").join(new), |id| rc.writable(id))
                .expect("a folder plan")
        };
        let (title, body) = folder_refusal(&plan("Holiday.webp+")).expect("refused");
        assert_eq!(tr(title, &[]), "The options window is for single files");
        assert_eq!(
            tr(body, &[("name", "Holiday"), ("plain", "Holiday.webp")]),
            "Holiday has its name back; nothing was converted. Rename it to Holiday.webp to convert with the standard settings."
        );
        assert!(folder_refusal(&plan("Holiday.webp+!")).is_some());
        for new in [
            "Holiday.webp",
            "Holiday.webp&",
            "Holiday.webp@512",
            "Holiday.webp!",
            "Holiday.webp&@512!",
        ] {
            assert_eq!(folder_refusal(&plan(new)), None, "{new}");
        }
    }

    #[test]
    fn the_queue_full_card_has_its_text() {
        crate::i18n::set("en");
        assert_eq!(
            tr("rename.queueFullBody", &[("count", "3")]),
            "Names changed back without converting: 3. Rename them again in smaller groups."
        );
    }

    /// Folder workers take the same slots as single jobs: with every slot
    /// held, a folder conversion waits instead of adding its own threads'
    /// worth of conversions on top.
    #[test]
    fn folder_and_single_jobs_share_the_budget() {
        let rc = RenameConvert::new(Arc::new(ConverterRegistry::standard()));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        image::RgbImage::from_pixel(16, 8, image::Rgb([10, 120, 200]))
            .save_with_format(&file, image::ImageFormat::Png)
            .unwrap();
        let plan = rule::FolderConvert {
            target: "webp".into(),
            modifiers: rule::Modifiers::default(),
            settled_path: dir.path().to_path_buf(),
        };
        let mut batch = rc.plan_folder(dir.path(), &plan).unwrap();
        assert_eq!(batch.files.len(), 1);

        let held: Vec<_> = (0..rc.slots.max)
            .map(|_| rc.slots.take(|| false).unwrap())
            .collect();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let counts = rc.run_folder(&mut batch, &plan, Instant::now());
                let _ = done_tx.send(counts);
            });
            assert!(
                done_rx
                    .recv_timeout(std::time::Duration::from_millis(300))
                    .is_err(),
                "converted while every slot was taken"
            );
            drop(held);
            let counts = done_rx
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("converted once a slot was free");
            assert_eq!(counts.done, 1);
        });
        assert!(dir.path().join("a.webp").exists());
    }
}
