// ==============================================================================
// OWNERSHIP:
//   Continuous auto-convert folders ("Watch Folders", GitHub Issue #17):
//   - Manages per-folder rules persisted in `settings::Settings::watch_folders`.
//   - Coordinates dedicated directory watchers (`settle.rs`), Explorer visual
//     folder badges (`badge.rs`), idempotency stamps (`state.rs`), shared worker
//     slots + single-FFmpeg gate, and quiet per-folder notification coalescing.
// ==============================================================================
pub mod badge;
pub mod settle;
pub mod state;

use crate::core::app_error::AppError;
use crate::core::conversion::options::declared_only;
use crate::core::conversion::pipeline::convert;
use crate::core::conversion::registry::ConverterRegistry;
use crate::core::conversion::traits::ExecContext;
use crate::core::conversion::types::{
    find_descriptor, large_input, AssetFamily, ConversionRequest, OutputFormat,
};
use crate::core::sniff::{canonical_ext, same_format, sniff_file, try_sniff_file};
use crate::i18n::{join_sentences, tr, tr_n};
use crate::receipt::{Receipt, Tone};
use crate::rename_convert::{
    self, apply, needs_ffmpeg, queue, watch, FolderCounts, RenameConvert, Slots,
};
use crate::settings::WatchFolderRule;
use settle::{DirEntryMeta, RawWatchMsg, SettledFile};
use state::{
    file_index_id, is_self_produced, record_self_produced, safe_source_stamp, Seen, SourceStamp,
    StampKind, WatchStateStore,
};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;

const HISTORY_BATCH: usize = 128;
const HISTORY_DELAY: Duration = Duration::from_millis(500);
const MAX_QUEUED_WATCH_JOBS: usize = 2_000;
/// A file that settles while the conversion queue is full waits this long in
/// the settle list and is looked at again (never dropped).
const QUEUE_FULL_RETRY: Duration = Duration::from_secs(2);
const WORKER_IDLE: Duration = Duration::from_secs(30);
const BATCH_QUIET_GAP: Duration = Duration::from_millis(800);

static HAS_WATCHED_PATHS: AtomicBool = AtomicBool::new(false);
static WATCHED_PATH_KEYS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();

fn strip_verbatim_str(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

pub(crate) fn norm_path_key(raw: &str) -> String {
    strip_verbatim_str(raw)
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

fn sync_watched_path_index(rules: &[WatchFolderRule]) {
    let keys: Vec<String> = rules.iter().map(|r| norm_path_key(&r.path)).collect();
    HAS_WATCHED_PATHS.store(!keys.is_empty(), Ordering::Relaxed);
    let cell = WATCHED_PATH_KEYS.get_or_init(|| RwLock::new(Vec::new()));
    *cell.write().unwrap_or_else(|e| e.into_inner()) = keys;
}

/// Fast lock-free-when-empty check used by the drive rename watcher so plain
/// Explorer renames (`A` → `B`), ancestor renames (`ProjectA` → `ProjectB`),
/// or deletions (`A` → `$Recycle.Bin`) of an already-watched folder reach
/// `on_directory_renamed`.
pub fn is_watched_path(path: &Path) -> bool {
    if !HAS_WATCHED_PATHS.load(Ordering::Relaxed) {
        return false;
    }
    let Some(cell) = WATCHED_PATH_KEYS.get() else {
        return false;
    };
    let candidate = norm_path_key(&path.to_string_lossy());
    if candidate.is_empty() {
        return false;
    }
    let prefix = format!("{candidate}\\");
    cell.read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|k| k == &candidate || k.starts_with(&prefix))
}

/// Resolves the primary owning family for an output format (`can_read && can_write`
/// first, then write-only targets like `pdf`/`avif`). Prevents cross-family
/// extraction targets (`VideoHandler` writing `.mp3`) from falsely marking an
/// audio watch folder as requiring FFmpeg.
pub fn primary_family_for_target(
    registry: &ConverterRegistry,
    target: &str,
) -> Option<AssetFamily> {
    let families = [AssetFamily::Image, AssetFamily::Audio, AssetFamily::Video];
    for fam in &families {
        if let Some(h) = registry.get_handler(fam) {
            if find_descriptor(h.format_descriptors(), target)
                .is_some_and(|d| d.can_read && d.can_write)
            {
                return Some(fam.clone());
            }
        }
    }
    for fam in &families {
        if let Some(h) = registry.get_handler(fam) {
            if find_descriptor(h.format_descriptors(), target).is_some_and(|d| d.can_write) {
                return Some(fam.clone());
            }
        }
    }
    None
}

fn sanitize_rule_options(
    registry: &ConverterRegistry,
    target: &str,
    options: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let Some(fam) = primary_family_for_target(registry, target) else {
        return serde_json::Map::new();
    };
    let Some(handler) = registry.get_handler(&fam) else {
        return serde_json::Map::new();
    };
    let specs = handler.output_options(target);
    match declared_only(&serde_json::Value::Object(options.clone()), &specs) {
        serde_json::Value::Object(mut clean) => {
            for req_key in crate::core::conversion::options::REQUEST_KEYS {
                clean.remove(*req_key);
            }
            clean
        }
        _ => serde_json::Map::new(),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct WatchFolderRuleStatus {
    #[serde(flatten)]
    pub rule: WatchFolderRule,
    pub watching: bool,
    pub missing_paused: bool,
    pub active_jobs: usize,
    pub needs_ffmpeg: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct WatchFoldersStatus {
    pub enabled: bool,
    pub folder_badges: bool,
    pub ffmpeg_available: bool,
    pub rules: Vec<WatchFolderRuleStatus>,
}

struct LiveRule {
    generation: u64,
    watching_thread_gen: Option<u64>,
    cancel: Option<Arc<settle::WatcherCancel>>,
    job_token: CancellationToken,
    watching: bool,
    missing_paused: bool,
    active_jobs: usize,
}

impl LiveRule {
    fn new(parent_token: &CancellationToken) -> Self {
        Self {
            generation: 0,
            watching_thread_gen: None,
            cancel: None,
            job_token: parent_token.child_token(),
            watching: false,
            missing_paused: false,
            active_jobs: 0,
        }
    }
}

struct WatchBatch {
    folder_name: String,
    target: String,
    keep_original: bool,
    counts: FolderCounts,
    large: usize,
    single_pair: Option<(String, String)>,
    first_error: Option<String>,
    started_at: Instant,
    last_activity: Instant,
    flusher_running: bool,
}

struct ActiveJobGuard {
    wf: Arc<WatchFolders>,
    rule_id: String,
    app: Option<AppHandle>,
}

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        self.wf
            .decrement_active_job(&self.rule_id, self.app.as_ref());
    }
}

struct WatchTask {
    rule_id: String,
    path: PathBuf,
    stamp: SourceStamp,
    claim: rename_convert::Claim,
    _job_guard: ActiveJobGuard,
}

struct OutputClaim {
    reserved: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for OutputClaim {
    fn drop(&mut self) {
        self.reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

pub struct WatchFolders {
    registry: Arc<ConverterRegistry>,
    rename_convert: Arc<RenameConvert>,
    pub enabled: AtomicBool,
    pub folder_badges: AtomicBool,
    quitting: AtomicBool,
    /// The saved rules could not be read at start. The list in memory is then
    /// not the user's, and must not be written over theirs.
    rules_unread: AtomicBool,
    shutdown_token: Mutex<CancellationToken>,
    data_dir: Mutex<Option<PathBuf>>,
    rules: Mutex<Vec<WatchFolderRule>>,
    live: Mutex<HashMap<String, LiveRule>>,
    store: Mutex<WatchStateStore>,
    batches: Mutex<HashMap<String, WatchBatch>>,
    reserved_outputs: Arc<Mutex<HashSet<String>>>,
    raw_tx: OnceLock<Sender<RawWatchMsg>>,
    ffmpeg_slots: Slots,
    queue: queue::WorkQueue<WatchTask>,
    queue_cap: usize,
    /// False while `zc-watch-init` loads the saved rules.
    ready: (Mutex<bool>, std::sync::Condvar),
    toggle_lock: Mutex<()>,
    /// Rules that already opened the FFmpeg settings this session.
    ffmpeg_prompted: Mutex<HashSet<String>>,
}

/// What the settle coordinator reports to, on its own thread.
struct Host {
    wf: Arc<WatchFolders>,
    app: AppHandle,
}

impl settle::SettleHost for Host {
    fn settled(&self, file: SettledFile) {
        self.wf.on_file_settled(Some(&self.app), file);
    }

    fn watch_state(&self, rule_id: String, generation: u64, watching: bool, gone: bool) {
        self.wf
            .on_watch_state_changed(&self.app, &rule_id, generation, watching, gone);
    }

    fn moved(&self, rule_id: String, generation: u64, from: PathBuf, to: PathBuf) {
        self.wf
            .on_watch_moved(&self.app, &rule_id, generation, &from, &to);
    }

    fn already_handled(&self, rule_id: &str, entry: &DirEntryMeta) -> bool {
        self.wf.already_handled(rule_id, entry)
    }

    fn has_room(&self) -> bool {
        self.wf.queue_has_room()
    }
}

impl WatchFolders {
    pub fn new(registry: Arc<ConverterRegistry>, rename_convert: Arc<RenameConvert>) -> Arc<Self> {
        Self::with_queue_cap(registry, rename_convert, MAX_QUEUED_WATCH_JOBS)
    }

    fn with_queue_cap(
        registry: Arc<ConverterRegistry>,
        rename_convert: Arc<RenameConvert>,
        queue_cap: usize,
    ) -> Arc<Self> {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        Arc::new(Self {
            registry,
            rename_convert,
            enabled: AtomicBool::new(true),
            folder_badges: AtomicBool::new(true),
            quitting: AtomicBool::new(false),
            rules_unread: AtomicBool::new(false),
            shutdown_token: Mutex::new(CancellationToken::new()),
            data_dir: Mutex::new(None),
            rules: Mutex::new(Vec::new()),
            live: Mutex::new(HashMap::new()),
            store: Mutex::new(WatchStateStore::default()),
            batches: Mutex::new(HashMap::new()),
            reserved_outputs: Arc::new(Mutex::new(HashSet::new())),
            raw_tx: OnceLock::new(),
            ffmpeg_slots: Slots::new(1),
            queue: queue::WorkQueue::new(workers, queue_cap, WORKER_IDLE),
            queue_cap,
            ready: (Mutex::new(true), std::sync::Condvar::new()),
            toggle_lock: Mutex::new(()),
            ffmpeg_prompted: Mutex::new(HashSet::new()),
        })
    }

    /// Room in the conversion queue: settled files wait (in the settle list)
    /// while it is half full, so a big folder never overflows it.
    fn queue_has_room(&self) -> bool {
        self.queue.len() < self.queue_cap.div_ceil(2)
    }

    /// Handled before, judged from the directory entry alone (rescans).
    fn already_handled(&self, rule_id: &str, entry: &DirEntryMeta) -> bool {
        let ffmpeg_missing = || crate::core::handlers::video::ffmpeg::locate().is_none();
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        // Lost history whose folder could not be listed yet: nothing in it
        // is known, so nothing in it is new.
        if store.baseline_everything && store.baseline_pending.iter().any(|id| id == rule_id) {
            return true;
        }
        store.handled_by_meta(
            rule_id,
            &entry.name.to_lowercase(),
            entry.metadata_stamp(),
            ffmpeg_missing,
        )
    }

    fn root_token(&self) -> CancellationToken {
        self.shutdown_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Reserves a conflict-free output path across concurrent worker threads so
    /// same-stem inputs (`ab.jpg` + `ab.png`) never collide on `ab.webp`.
    fn reserve_output_path(
        &self,
        base_out: &Path,
        overwrite: bool,
        same_as_input: bool,
    ) -> (PathBuf, OutputClaim) {
        let mut reserved = self
            .reserved_outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let stem = base_out
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let ext = base_out.extension().and_then(|s| s.to_str()).unwrap_or("");

        let allow_existing_base = overwrite && !same_as_input;
        let base_key = norm_path_key(&base_out.to_string_lossy());
        if (allow_existing_base || !base_out.exists()) && !reserved.contains(&base_key) {
            reserved.insert(base_key.clone());
            return (
                base_out.to_path_buf(),
                OutputClaim {
                    reserved: Arc::clone(&self.reserved_outputs),
                    key: base_key,
                },
            );
        }

        for i in 2..10_000 {
            let candidate = base_out.with_file_name(format!("{stem} ({i}).{ext}"));
            let key = norm_path_key(&candidate.to_string_lossy());
            if !candidate.exists() && !reserved.contains(&key) {
                reserved.insert(key.clone());
                return (
                    candidate,
                    OutputClaim {
                        reserved: Arc::clone(&self.reserved_outputs),
                        key,
                    },
                );
            }
        }

        let fallback = apply::free_name(base_out);
        let key = norm_path_key(&fallback.to_string_lossy());
        reserved.insert(key.clone());
        (
            fallback,
            OutputClaim {
                reserved: Arc::clone(&self.reserved_outputs),
                key,
            },
        )
    }

    pub fn set_data_dir(&self, dir: PathBuf) {
        let state_path = dir.join("watch-state.json");
        let loaded = WatchStateStore::load(&state_path);
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = loaded;
        *self.data_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    fn data_dir_clone(&self) -> Option<PathBuf> {
        self.data_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn state_file_path(&self) -> Option<PathBuf> {
        self.data_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.join("watch-state.json"))
    }

    fn icon_dir_path(&self) -> Option<PathBuf> {
        self.data_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.join("folder-icons"))
    }

    /// Sanitizes rules loaded from `app-settings.json` on startup so tampered,
    /// duplicate, or forbidden system paths can never be watched. Valid paths on
    /// temporarily unplugged drives stay enabled and wait for reconnection.
    fn sanitize_loaded_rules(
        &self,
        raw_rules: Vec<WatchFolderRule>,
    ) -> (Vec<WatchFolderRule>, bool) {
        let data_dir = self.data_dir_clone();
        let mut dirty = false;
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut seen_paths: HashSet<String> = HashSet::new();
        let mut seen_dir_ids: HashSet<(u32, u64)> = HashSet::new();
        let mut out = Vec::with_capacity(raw_rules.len());

        for mut rule in raw_rules {
            let target = canonical_ext(&rule.target_format.trim().to_ascii_lowercase());
            if target.is_empty() || !self.rename_convert.writable(&target) {
                dirty = true;
                continue;
            }
            if rule.target_format != target {
                rule.target_format = target;
                dirty = true;
            }
            let cleaned_opts =
                sanitize_rule_options(&self.registry, &rule.target_format, &rule.options);
            if cleaned_opts != rule.options {
                rule.options = cleaned_opts;
                dirty = true;
            }

            let raw_path = Path::new(rule.path.trim());
            if !raw_path.is_absolute() || rule.path.trim().is_empty() {
                dirty = true;
                continue;
            }

            match validate_configured_watch_path(raw_path, data_dir.as_deref()) {
                Ok(clean_path) => {
                    let clean_str = clean_path.to_string_lossy().into_owned();
                    if rule.path != clean_str {
                        rule.path = clean_str;
                        dirty = true;
                    }
                    if clean_path.is_dir() && rule.dir_id.is_none() {
                        rule.dir_id = file_index_id(&clean_path);
                        if rule.dir_id.is_some() {
                            dirty = true;
                        }
                    }
                }
                Err(_) => {
                    // Forbidden path (e.g. hand-edited C:\Windows or AppData): drop it.
                    dirty = true;
                    continue;
                }
            }

            let path_key = norm_path_key(&rule.path);
            if path_key.is_empty() || !seen_paths.insert(path_key) {
                dirty = true;
                continue;
            }
            if let Some((vol, idx)) = rule.dir_id {
                if vol != 0 && idx != 0 && !seen_dir_ids.insert((vol, idx)) {
                    dirty = true;
                    continue;
                }
            }

            if rule.id.trim().is_empty() || !seen_ids.insert(rule.id.clone()) {
                rule.id = uuid::Uuid::new_v4().simple().to_string();
                seen_ids.insert(rule.id.clone());
                dirty = true;
            }

            out.push(rule);
        }

        (out, dirty)
    }

    /// Starts the coordinator, then loads and checks the rules on the
    /// `zc-watch-init` thread: checking a folder on an offline network drive
    /// can take many seconds and must never hold up the window or the tray.
    pub fn start(self: &Arc<Self>, app: AppHandle) {
        *self.ready.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
        let (tx, rx) = std::sync::mpsc::channel::<RawWatchMsg>();
        let _ = self.raw_tx.set(tx);

        settle::spawn_settle_coordinator(
            rx,
            Host {
                wf: Arc::clone(self),
                app: app.clone(),
            },
        );

        let this_init = Arc::clone(self);
        let app_init = app;
        let spawned = std::thread::Builder::new()
            .name("zc-watch-init".into())
            .spawn(move || {
                this_init.load_rules(&app_init);
                this_init.set_ready();
                this_init.reconcile_watchers_and_badges(Some(&app_init));
                this_init.clean_pending_badges();
                crate::tray::refresh(&app_init);
                emit_changed(&app_init);
            });
        if spawned.is_err() {
            self.set_ready();
        }
    }

    fn set_ready(&self) {
        let (flag, cv) = &self.ready;
        *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// Changes to the rules wait until the saved ones are loaded, so a
    /// folder added in the first seconds is never overwritten by the load.
    fn wait_ready(&self) {
        let (flag, cv) = &self.ready;
        let mut ready = flag.lock().unwrap_or_else(|e| e.into_inner());
        while !*ready {
            ready = cv.wait(ready).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn load_rules(&self, app: &AppHandle) {
        let saved = crate::settings::load_saved(app);
        let unread = saved.is_none();
        let settings = saved.unwrap_or_else(crate::settings::safe_defaults);
        self.enabled
            .store(settings.auto_convert_folders, Ordering::Relaxed);
        self.folder_badges
            .store(settings.folder_badges, Ordering::Relaxed);
        if unread {
            // The history stays too: it belongs to the rules not read.
            self.rules_unread.store(true, Ordering::Relaxed);
            return;
        }

        let (sanitized, dirty) = self.sanitize_loaded_rules(settings.watch_folders);
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            *rules = sanitized;
            sync_watched_path_index(&rules);
            let valid_ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.retain_rules(&valid_ids);
            if dirty {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }
        if dirty {
            let _ = self.persist_rules(app);
        }
        self.queue_legacy_baseline();
    }

    /// A state file from 0.2.3 or earlier, or a history that is missing or
    /// unreadable while rules exist: every rule waits for
    /// [`Self::baseline_if_pending`].
    fn queue_legacy_baseline(&self) {
        let ids: Vec<String> = self
            .rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|r| r.id.clone())
            .collect();
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if (store.missing || store.unreadable) && !ids.is_empty() {
            // The records are gone (or out of reach): the files in each
            // folder are taken as handled before any of them is looked at, so
            // an old collection never looks new. (An unreadable file is not
            // saved over; this lasts until the next start.)
            store.missing = false;
            store.skips_recorded = true;
            store.baseline_everything = true;
            store.baseline_pending = ids;
            if let Some(sf) = self.state_file_path() {
                store.save(&sf);
            }
        } else if !store.skips_recorded {
            store.skips_recorded = true;
            store.baseline_pending = ids;
            if let Some(sf) = self.state_file_path() {
                store.save(&sf);
            }
        }
    }

    /// 0.2.3 and earlier recorded nothing for a file they could not read, so
    /// HEIC photos can sit unrecorded in a watched folder. Each rule from
    /// such a state file is baselined once, when its watch starts and before
    /// its rescan (a folder out of reach on the first start waits until it is
    /// back): files of formats read since are taken as handled, like the
    /// files of a newly added folder, so an update never converts (or
    /// recycles) them by surprise. "Convert existing files" still reaches
    /// them. Formats added later need no entry here: from now on a skipped
    /// file is recorded when it is seen.
    fn baseline_if_pending(&self, rule_id: &str) {
        const READ_SINCE_0_2_3: &[&str] = &["heic"];
        let everything = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .baseline_everything;
        let pending = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.baseline_pending.iter().any(|id| id == rule_id)
        };
        let Some(folder) = pending.then(|| self.rule_folder(rule_id)).flatten() else {
            return;
        };
        // Listed without the lock: an offline network folder can take a while.
        let Ok(entries) = settle::list_dir(&folder) else {
            return;
        };
        let newly_readable = |name: &str| {
            Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| READ_SINCE_0_2_3.contains(&canonical_ext(e).as_str()))
        };
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        for e in entries {
            let key = e.name.to_lowercase();
            let recorded = store
                .rules
                .get(rule_id)
                .is_some_and(|m| m.contains_key(&key));
            if !e.is_dir && !recorded && (everything || newly_readable(&e.name)) {
                store.record_existing(rule_id, key, e.vol, e.index, e.size, e.mtime);
            }
        }
        store.baseline_pending.retain(|id| id != rule_id);
        store.baseline_everything &= !store.baseline_pending.is_empty();
        if let Some(sf) = self.state_file_path() {
            store.save(&sf);
        }
    }

    /// Writes the rules to the settings file. The copy is taken inside the
    /// settings lock, so two saves at once can never write an older list
    /// over a newer one.
    fn persist_rules(&self, app: &AppHandle) -> Result<(), String> {
        if self.rules_unread.load(Ordering::Relaxed) {
            return Err("Your saved folders could not be read when ZeroConverter started, so nothing was changed. Quit ZeroConverter from the tray and start it again.".into());
        }
        crate::settings::save(app, |s| {
            s.watch_folders = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        })
    }

    /// Takes a removed rule's badge off its folder, or, when the folder is
    /// out of reach (a USB drive that is out, a share that is down),
    /// remembers to do it once the folder is back.
    fn strip_badge_or_remember(&self, folder: &Path) {
        if folder.is_dir() {
            let _ = badge::remove_desktop_ini(folder, false);
            return;
        }
        let key = norm_path_key(&folder.to_string_lossy());
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if store
            .pending_badge_cleanup
            .iter()
            .any(|p| norm_path_key(p) == key)
        {
            return;
        }
        store
            .pending_badge_cleanup
            .push(folder.to_string_lossy().into_owned());
        if let Some(sf) = self.state_file_path() {
            store.save(&sf);
        }
    }

    /// Removes badges left on folders that were offline when their rule
    /// went away, for those that are back. A folder a rule watches again
    /// keeps its badge.
    fn clean_pending_badges(&self) {
        let pending = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if store.pending_badge_cleanup.is_empty() {
                return;
            }
            store.pending_badge_cleanup.clone()
        };
        let watched: HashSet<String> = self
            .rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|r| norm_path_key(&r.path))
            .collect();
        let mut done: Vec<String> = Vec::new();
        for p in pending {
            let folder = PathBuf::from(&p);
            if watched.contains(&norm_path_key(&p)) {
                done.push(p);
            } else if folder.is_dir() {
                let _ = badge::remove_desktop_ini(&folder, false);
                done.push(p);
            }
        }
        if done.is_empty() {
            return;
        }
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.pending_badge_cleanup.retain(|p| !done.contains(p));
        if let Some(sf) = self.state_file_path() {
            store.save(&sf);
        }
    }

    pub fn has_rules(&self) -> bool {
        !self
            .rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub fn status(&self) -> WatchFoldersStatus {
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let list = rules
            .into_iter()
            .map(|rule| {
                let st = live.get(&rule.id);
                let needs_ff = self.target_may_need_ffmpeg(&rule.target_format);
                WatchFolderRuleStatus {
                    watching: st.is_some_and(|l| l.watching),
                    missing_paused: st.is_some_and(|l| l.missing_paused),
                    active_jobs: st.map_or(0, |l| l.active_jobs),
                    needs_ffmpeg: needs_ff,
                    rule,
                }
            })
            .collect();
        WatchFoldersStatus {
            enabled: self.enabled.load(Ordering::Relaxed),
            folder_badges: self.folder_badges.load(Ordering::Relaxed),
            ffmpeg_available: crate::core::handlers::video::ffmpeg::locate().is_some(),
            rules: list,
        }
    }

    pub fn target_may_need_ffmpeg(&self, target: &str) -> bool {
        primary_family_for_target(&self.registry, target)
            .is_some_and(|fam| self.registry.needs_ffmpeg(&fam, target))
    }

    /// Flips the master switch (the tray item). Runs off the main thread;
    /// two quick clicks apply one after the other.
    pub fn toggle_enabled(self: &Arc<Self>, app: &AppHandle) -> Result<(), String> {
        self.wait_ready();
        let _one_at_a_time = self.toggle_lock.lock().unwrap_or_else(|e| e.into_inner());
        let next = !self.enabled.load(Ordering::Relaxed);
        self.set_enabled(app, next)
    }

    pub fn set_enabled(self: &Arc<Self>, app: &AppHandle, enabled: bool) -> Result<(), String> {
        self.wait_ready();
        self.enabled.store(enabled, Ordering::Relaxed);
        let res = crate::settings::save(app, |s| s.auto_convert_folders = enabled);
        self.reconcile_watchers_and_badges(Some(app));
        crate::tray::refresh(app);
        emit_changed(app);
        res
    }

    pub fn set_folder_badges(
        self: &Arc<Self>,
        app: &AppHandle,
        enabled: bool,
    ) -> Result<(), String> {
        self.wait_ready();
        self.folder_badges.store(enabled, Ordering::Relaxed);
        let res = crate::settings::save(app, |s| s.folder_badges = enabled);
        self.reconcile_watchers_and_badges(Some(app));
        emit_changed(app);
        res
    }

    /// Re-syncs Explorer `desktop.ini` badges (for example when the UI language
    /// changes so hover `InfoTip` strings update in place).
    pub fn refresh_badges(self: &Arc<Self>) {
        let global_on =
            self.enabled.load(Ordering::Relaxed) && !self.quitting.load(Ordering::Relaxed);
        let badges_on = self.folder_badges.load(Ordering::Relaxed);
        let Some(icons) = self.icon_dir_path() else {
            return;
        };
        let tip_prefix = tr("autoConvert.badgeTip", &[]);
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let paused_ids: HashSet<String> = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, l)| l.missing_paused)
            .map(|(id, _)| id.clone())
            .collect();

        for rule in rules {
            let active = global_on && rule.enabled && !paused_ids.contains(&rule.id);
            let badge_fmt = (active && badges_on).then_some(rule.target_format.as_str());
            badge::sync_folder_badge(Path::new(&rule.path), &icons, badge_fmt, &tip_prefix);
        }
    }

    fn validate_interactive_folder(&self, path: &Path) -> Result<PathBuf, String> {
        if !path.is_absolute() || !path.is_dir() {
            return Err(tr("autoConvert.errChooseFolder", &[]));
        }
        let data_dir = self.data_dir_clone();
        validate_configured_watch_path(path, data_dir.as_deref())
    }

    /// Creates or updates a watch-folder rule from Settings or IPC.
    /// When `convert_existing` is `false` (Settings `+ Add folder`), pre-existing
    /// files in the folder are baselined with `safe_source_stamp` so adding an
    /// existing folder never recycles old files by surprise.
    pub fn upsert_rule(
        self: &Arc<Self>,
        app: &AppHandle,
        rule: WatchFolderRule,
        convert_existing: bool,
    ) -> Result<WatchFolderRule, String> {
        let result = self.upsert_rule_with(rule, convert_existing, || self.persist_rules(app));
        crate::tray::refresh(app);
        emit_changed(app);
        result
    }

    /// [`Self::upsert_rule`] with the settings save passed in. A rule with an
    /// ID edits that rule and fails when it is gone (a late save must not
    /// bring back a removed folder); a rule without one is added, unless its
    /// folder already has a rule, which is then left as it is. Nothing takes
    /// effect (watcher, records, badge) unless the save succeeds; a failed
    /// save puts the previous rule back.
    fn upsert_rule_with(
        self: &Arc<Self>,
        mut rule: WatchFolderRule,
        convert_existing: bool,
        persist: impl FnOnce() -> Result<(), String>,
    ) -> Result<WatchFolderRule, String> {
        self.wait_ready();
        let canonical_dir = self.validate_interactive_folder(Path::new(&rule.path))?;
        let target = canonical_ext(&rule.target_format.trim().to_ascii_lowercase());
        if target.is_empty() || !self.rename_convert.writable(&target) {
            return Err(tr(
                "autoConvert.errUnsupportedFormat",
                &[("format", &rule.target_format)],
            ));
        }
        rule.path = canonical_dir.to_string_lossy().into_owned();
        rule.target_format = target;
        rule.dir_id = file_index_id(&canonical_dir);
        rule.options = sanitize_rule_options(&self.registry, &rule.target_format, &rule.options);

        let mut restart_watcher;
        let mut clear_all_stamps = false;
        let mut clear_large = false;
        let mut old_badge_to_strip: Option<PathBuf> = None;
        let prev: Option<WatchFolderRule>;

        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let pos = if rule.id.is_empty() {
                let pos = rules.iter().position(|r| {
                    same_folder_path(&r.path, &rule.path)
                        || (rule.dir_id.is_some_and(|(v, i)| v != 0 && i != 0)
                            && r.dir_id == rule.dir_id)
                });
                if let Some(idx) = pos {
                    // Added again: the folder keeps its own choices.
                    return Ok(rules[idx].clone());
                }
                None
            } else {
                Some(
                    rules
                        .iter()
                        .position(|r| r.id == rule.id)
                        .ok_or_else(|| tr("autoConvert.errRuleNotFound", &[]))?,
                )
            };
            prev = pos.map(|idx| rules[idx].clone());
            match pos {
                Some(idx) => {
                    let prev = &rules[idx];
                    let path_changed = !same_folder_path(&prev.path, &rule.path);
                    if path_changed {
                        old_badge_to_strip = Some(PathBuf::from(&prev.path));
                    }
                    restart_watcher =
                        path_changed || prev.dir_id != rule.dir_id || prev.enabled != rule.enabled;
                    (clear_all_stamps, clear_large) =
                        records_to_forget(prev, &rule, path_changed, convert_existing);
                    rules[idx] = rule.clone();
                }
                None => {
                    restart_watcher = true;
                    rule.id = uuid::Uuid::new_v4().simple().to_string();
                    rules.push(rule.clone());
                }
            }
            sync_watched_path_index(&rules);
        }
        let is_new = prev.is_none();

        // The records come before the saved rule: a rule saved without them
        // would convert the folder's old files on the next start.
        if is_new && !convert_existing && !self.baseline_existing_files(&rule.id, &canonical_dir) {
            self.undo_upsert(&rule.id, None);
            return Err(tr("autoConvert.errFolderMissing", &[]));
        }
        if let Err(e) = persist() {
            self.undo_upsert(&rule.id, prev);
            return Err(e);
        }

        let root_tok = self.root_token();
        let mut new_gen_to_send: Option<u64> = None;
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let entry = live
                .entry(rule.id.clone())
                .or_insert_with(|| LiveRule::new(&root_tok));
            if entry.missing_paused {
                entry.missing_paused = false;
                restart_watcher = true;
            }
            if !rule.enabled {
                entry.job_token.cancel();
            } else if entry.job_token.is_cancelled() {
                entry.job_token = root_tok.child_token();
            }
            if restart_watcher {
                entry.generation = entry.generation.wrapping_add(1);
                entry.watching_thread_gen = None;
                new_gen_to_send = Some(entry.generation);
                if let Some(prev_cancel) = entry.cancel.take() {
                    prev_cancel.cancel();
                }
            }
        }

        if let (Some(gen), Some(tx)) = (new_gen_to_send, self.raw_tx.get()) {
            let _ = tx.send(RawWatchMsg::SetRuleGen {
                rule_id: rule.id.clone(),
                generation: gen,
            });
        }
        if let Some(old_folder) = old_badge_to_strip {
            self.strip_badge_or_remember(&old_folder);
        }

        if clear_all_stamps || clear_large {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let dirty_store = if clear_all_stamps {
                store.remove_rule(&rule.id)
            } else {
                store.clear_skipped_large(&rule.id)
            };
            if dirty_store {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }

        self.reconcile_watchers_and_badges(None);

        if convert_existing && rule.enabled && self.enabled.load(Ordering::Relaxed) {
            if let Some(tx) = self.raw_tx.get() {
                let _ = tx.send(RawWatchMsg::Rescan {
                    rule_id: rule.id.clone(),
                    generation: None,
                    folder: canonical_dir,
                    cold_start: true,
                });
            }
        }
        Ok(rule)
    }

    /// Puts the rule list back as it was before an upsert of `id` that could
    /// not be saved: `prev` again, or no rule at all (with the records the
    /// new one got).
    fn undo_upsert(&self, id: &str, prev: Option<WatchFolderRule>) {
        let was_new = prev.is_none();
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            match prev {
                Some(prev) => {
                    if let Some(r) = rules.iter_mut().find(|r| r.id == id) {
                        *r = prev;
                    }
                }
                None => rules.retain(|r| r.id != id),
            }
            sync_watched_path_index(&rules);
        }
        if was_new {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if store.remove_rule(id) {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }
    }

    /// Upserts a watch-folder rule from an Explorer `!` gesture (`A.webp!`,
    /// `A` → `A.png!`, `Inbox` → `Photos.webp!`), preserving any pre-existing
    /// `overwrite`, `allow_large`, and non-conflicting encoder options on that
    /// folder in a single atomic save.
    pub fn upsert_from_explorer(
        self: &Arc<Self>,
        app: &AppHandle,
        renamed_from: Option<&Path>,
        folder: &Path,
        target_format: &str,
        recycle_original: bool,
        max_size: Option<u32>,
    ) -> Result<WatchFolderRule, String> {
        self.wait_ready();
        // First relocate any descendant watched subfolders if `renamed_from` was
        // an ancestor directory whose own name also changed (`OldBox` -> `NewBox.webp!`).
        if let Some(old_dir) = renamed_from {
            if !same_folder_path(&old_dir.to_string_lossy(), &folder.to_string_lossy()) {
                self.relocate_descendants_only(old_dir, folder);
            }
        }

        let existing = {
            let dir_id = file_index_id(folder);
            let folder_str = folder.to_string_lossy();
            let old_str = renamed_from.map(|p| p.to_string_lossy().into_owned());
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            rules
                .iter()
                .find(|r| {
                    same_folder_path(&r.path, &folder_str)
                        || old_str
                            .as_deref()
                            .is_some_and(|o| same_folder_path(&r.path, o))
                        || (dir_id.is_some_and(|(v, i)| v != 0 && i != 0) && r.dir_id == dir_id)
                })
                .cloned()
        };

        let mut options = existing
            .as_ref()
            .map(|r| r.options.clone())
            .unwrap_or_default();
        if let Some(px) = max_size {
            options.insert("resize_mode".into(), "fit_box".into());
            options.insert("resize_width".into(), px.into());
            options.insert("resize_height".into(), px.into());
        }

        let rule = WatchFolderRule {
            id: existing.as_ref().map_or_else(String::new, |r| r.id.clone()),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: None,
            target_format: target_format.to_string(),
            recycle_original,
            overwrite: existing.as_ref().is_some_and(|r| r.overwrite),
            allow_large: existing.as_ref().is_some_and(|r| r.allow_large),
            options,
        };
        self.upsert_rule(app, rule, true)
    }

    /// Making a new `X.webp!` folder while the master switch is off turns
    /// it on for that folder only: every other folder stays paused (it is
    /// paused on its own now), instead of all of them resuming.
    pub fn enable_only_for(
        self: &Arc<Self>,
        app: &AppHandle,
        folder: &Path,
        renamed_from: Option<&Path>,
    ) -> Result<(), String> {
        self.wait_ready();
        let _one_at_a_time = self.toggle_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.enabled.load(Ordering::Relaxed) {
            return Ok(());
        }
        pause_other_rules(
            &mut self.rules.lock().unwrap_or_else(|e| e.into_inner()),
            folder,
            renamed_from,
            file_index_id(folder),
        );
        self.enabled.store(true, Ordering::Relaxed);
        let res = crate::settings::save(app, |s| {
            s.auto_convert_folders = true;
            s.watch_folders = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        });
        self.reconcile_watchers_and_badges(Some(app));
        crate::tray::refresh(app);
        emit_changed(app);
        res
    }

    fn relocate_descendants_only(&self, old_dir: &Path, new_dir: &Path) {
        let root_tok = self.root_token();
        let mut gen_updates = Vec::new();
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let mut any = false;
            for rule in rules.iter_mut() {
                if same_folder_path(&rule.path, &old_dir.to_string_lossy()) {
                    continue;
                }
                if let Some(next_path) = relocate_under_renamed_dir(&rule.path, old_dir, new_dir) {
                    any = true;
                    rule.path = next_path.to_string_lossy().into_owned();
                    rule.dir_id = file_index_id(&next_path);
                    let entry = live
                        .entry(rule.id.clone())
                        .or_insert_with(|| LiveRule::new(&root_tok));
                    entry.generation = entry.generation.wrapping_add(1);
                    entry.watching_thread_gen = None;
                    if let Some(prev_cancel) = entry.cancel.take() {
                        prev_cancel.cancel();
                    }
                    gen_updates.push((rule.id.clone(), entry.generation));
                }
            }
            if any {
                sync_watched_path_index(&rules);
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            for (rule_id, generation) in gen_updates {
                let _ = tx.send(RawWatchMsg::SetRuleGen {
                    rule_id,
                    generation,
                });
            }
        }
    }

    pub fn remove_rule(self: &Arc<Self>, app: &AppHandle, id: &str) -> Result<(), String> {
        let result = self.remove_rule_with(id, || self.persist_rules(app));
        crate::tray::refresh(app);
        emit_changed(app);
        result
    }

    /// [`Self::remove_rule`] with the settings save passed in. The rule list
    /// is saved first: when that fails, the rule goes back in place and its
    /// watch and records stay as they were (a rule that came back on the next
    /// start without its records would convert the folder's old files).
    fn remove_rule_with(
        self: &Arc<Self>,
        id: &str,
        persist: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.wait_ready();
        let removed = {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let pos = rules.iter().position(|r| r.id == id);
            let out = pos.map(|idx| (idx, rules.remove(idx)));
            sync_watched_path_index(&rules);
            out
        };
        if let Err(e) = persist() {
            if let Some((idx, rule)) = removed {
                let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
                let idx = idx.min(rules.len());
                rules.insert(idx, rule);
                sync_watched_path_index(&rules);
            }
            return Err(e);
        }
        let removed_path = removed.map(|(_, r)| PathBuf::from(r.path));
        if let Some(prev) = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
        {
            prev.job_token.cancel();
            if let Some(cancel) = prev.cancel {
                cancel.cancel();
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            let _ = tx.send(RawWatchMsg::DropRule {
                rule_id: id.to_string(),
            });
        }
        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if store.remove_rule(id) {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }
        if let Some(folder) = removed_path {
            self.strip_badge_or_remember(&folder);
        }
        Ok(())
    }

    /// A normal rescan keeps the history. Only entries marked as waiting
    /// for FFmpeg become eligible again now that it is available.
    pub fn ffmpeg_installed(&self) {
        let Some(tx) = self.raw_tx.get() else { return };
        if !self.enabled.load(Ordering::Relaxed) || self.quitting.load(Ordering::SeqCst) {
            return;
        }
        let waiting: HashSet<String> = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rules
            .iter()
            .filter(|(_, entries)| entries.values().any(|e| e.needs_ffmpeg))
            .map(|(id, _)| id.clone())
            .collect();
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        for rule in rules
            .iter()
            .filter(|r| r.enabled && waiting.contains(&r.id))
        {
            if let Some(st) = live
                .get(&rule.id)
                .filter(|s| s.watching && !s.missing_paused)
            {
                let _ = tx.send(RawWatchMsg::Rescan {
                    rule_id: rule.id.clone(),
                    generation: Some(st.generation),
                    folder: PathBuf::from(&rule.path),
                    cold_start: false,
                });
            }
        }
    }

    /// Triggers an immediate scan of existing files inside `rule_id`.
    /// Clears `Failed` and `SkippedLarge` stamps so retried files convert, while
    /// preserving `Converted` stamps when `overwrite` is off and the target file
    /// still sits in the folder (preventing duplicate `(2)` outputs).
    pub fn scan_rule_now(&self, rule_id: &str) -> Result<(), String> {
        self.wait_ready();
        let (folder, target_format, overwrite) = {
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let r = rules
                .iter()
                .find(|r| r.id == rule_id)
                .ok_or_else(|| tr("autoConvert.errRuleNotFound", &[]))?;
            if !r.enabled || !self.enabled.load(Ordering::Relaxed) {
                return Err(tr("autoConvert.errEnableFirst", &[]));
            }
            (PathBuf::from(&r.path), r.target_format.clone(), r.overwrite)
        };
        if !folder.is_dir() {
            return Err(tr("autoConvert.errFolderMissing", &[]));
        }
        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let dirty = if overwrite {
                store.remove_rule(rule_id)
            } else {
                let mut changed = store.clear_non_converted(rule_id);
                if let Some(map) = store.rules.get_mut(rule_id) {
                    let before = map.len();
                    map.retain(|file_key, _| {
                        let out = folder.join(file_key).with_extension(&target_format);
                        out.is_file()
                    });
                    changed |= map.len() != before;
                }
                changed
            };
            if dirty {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            let _ = tx.send(RawWatchMsg::Rescan {
                rule_id: rule_id.to_string(),
                generation: None,
                folder,
                cold_start: true,
            });
        }
        Ok(())
    }

    /// Updates watched folders' stored paths when the user renames the folder
    /// or one of its ancestor directories in Explorer (or pauses and strips
    /// badges if moved into `$Recycle.Bin` or a forbidden system path).
    pub fn on_directory_renamed(self: &Arc<Self>, app: &AppHandle, old: &Path, new: &Path) {
        self.wait_ready();
        let new_lower = new
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let in_recycle_bin = new_lower.contains("\\$recycle.bin\\");
        let data_dir = self.data_dir_clone();
        let root_tok = self.root_token();

        let mut changed = false;
        let mut paused_title: Option<String> = None;
        let mut badges_to_strip: Vec<PathBuf> = Vec::new();
        let mut gen_updates: Vec<(String, u64)> = Vec::new();
        let mut drop_rules: Vec<String> = Vec::new();

        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            for rule in rules.iter_mut() {
                let Some(next_path) = relocate_under_renamed_dir(&rule.path, old, new) else {
                    continue;
                };
                changed = true;
                let prev_display = folder_display_name(Path::new(&rule.path));
                let entry = live
                    .entry(rule.id.clone())
                    .or_insert_with(|| LiveRule::new(&root_tok));
                entry.generation = entry.generation.wrapping_add(1);
                entry.watching_thread_gen = None;
                if let Some(prev_cancel) = entry.cancel.take() {
                    prev_cancel.cancel();
                }
                gen_updates.push((rule.id.clone(), entry.generation));

                let validated = if in_recycle_bin {
                    Err(String::new())
                } else {
                    validate_configured_watch_path(&next_path, data_dir.as_deref())
                };

                match validated {
                    Ok(canon_next) => {
                        rule.path = canon_next.to_string_lossy().into_owned();
                        rule.dir_id = file_index_id(&canon_next);
                    }
                    Err(_) => {
                        badges_to_strip.push(next_path.clone());
                        if !in_recycle_bin {
                            rule.path = next_path.to_string_lossy().into_owned();
                            rule.dir_id = None;
                        }
                        rule.enabled = false;
                        entry.missing_paused = true;
                        entry.watching = false;
                        entry.job_token.cancel();
                        drop_rules.push(rule.id.clone());
                        if paused_title.is_none() {
                            paused_title = Some(prev_display);
                        }
                    }
                }
            }
            if changed {
                sync_watched_path_index(&rules);
            }
        }
        if !changed {
            return;
        }
        if let Some(tx) = self.raw_tx.get() {
            for (rule_id, generation) in gen_updates {
                let _ = tx.send(RawWatchMsg::SetRuleGen {
                    rule_id,
                    generation,
                });
            }
            for rule_id in drop_rules {
                let _ = tx.send(RawWatchMsg::DropRule { rule_id });
            }
        }
        for p in badges_to_strip {
            self.strip_badge_or_remember(&p);
        }

        let _ = self.persist_rules(app);
        self.reconcile_watchers_and_badges(Some(app));
        crate::tray::refresh(app);
        emit_changed(app);

        if let Some(name) = paused_title {
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Warning,
                    title: name,
                    body: tr("autoConvert.pausedDeleted", &[]),
                },
            );
        }
    }

    /// Records every file already in `folder` (hidden ones and cloud
    /// placeholders too, from the directory listing alone: nothing is opened
    /// or downloaded) so adding a folder never converts what was there.
    /// `false` when the folder could not be listed or the records not saved:
    /// then the folder must not be watched.
    fn baseline_existing_files(&self, rule_id: &str, folder: &Path) -> bool {
        let Ok(entries) = settle::list_dir(folder) else {
            return false;
        };
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        for e in entries.into_iter().filter(|e| !e.is_dir) {
            store.record_existing(
                rule_id,
                e.name.to_lowercase(),
                e.vol,
                e.index,
                e.size,
                e.mtime,
            );
        }
        self.state_file_path()
            .is_some_and(|sf| store.try_save(&sf).is_ok())
    }

    fn reconcile_watchers_and_badges(self: &Arc<Self>, _app: Option<&AppHandle>) {
        let global_on =
            self.enabled.load(Ordering::Relaxed) && !self.quitting.load(Ordering::Relaxed);
        let badges_on = self.folder_badges.load(Ordering::Relaxed);
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let icon_dir = self.icon_dir_path();
        let tip_prefix = tr("autoConvert.badgeTip", &[]);
        let root_tok = self.root_token();

        let mut badge_ops: Vec<(PathBuf, Option<String>)> = Vec::with_capacity(rules.len());
        let mut gen_updates: Vec<(String, u64)> = Vec::new();

        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let valid_ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
            live.retain(|id, st| {
                let keep = valid_ids.contains(id);
                if !keep {
                    st.job_token.cancel();
                    if let Some(cancel) = st.cancel.take() {
                        cancel.cancel();
                    }
                }
                keep
            });

            for rule in &rules {
                let folder = PathBuf::from(&rule.path);
                let st = live
                    .entry(rule.id.clone())
                    .or_insert_with(|| LiveRule::new(&root_tok));
                let should_watch = global_on && rule.enabled && !st.missing_paused;

                let badge_fmt = (should_watch && badges_on).then(|| rule.target_format.clone());
                badge_ops.push((folder.clone(), badge_fmt));

                if !should_watch {
                    st.job_token.cancel();
                    if st.watching || st.watching_thread_gen.is_some() || st.cancel.is_some() {
                        st.watching = false;
                        st.watching_thread_gen = None;
                        st.generation = st.generation.wrapping_add(1);
                        gen_updates.push((rule.id.clone(), st.generation));
                        if let Some(cancel) = st.cancel.take() {
                            cancel.cancel();
                        }
                    }
                    continue;
                }

                if st.job_token.is_cancelled() {
                    st.job_token = root_tok.child_token();
                }

                if st.watching_thread_gen == Some(st.generation) {
                    continue;
                }
                if let Some(prev_cancel) = st.cancel.take() {
                    prev_cancel.cancel();
                }

                if let Some(tx) = self.raw_tx.get().cloned() {
                    let gen = st.generation;
                    st.watching_thread_gen = Some(gen);
                    gen_updates.push((rule.id.clone(), gen));
                    let this = Arc::clone(self);
                    let rid = rule.id.clone();
                    let rid_check = rule.id.clone();
                    let dir_id = rule.dir_id;
                    let cancel =
                        settle::spawn_folder_watcher(rid, gen, folder, dir_id, tx, move || {
                            if this.quitting.load(Ordering::Relaxed)
                                || !this.enabled.load(Ordering::Relaxed)
                            {
                                return false;
                            }
                            let mut live = this.live.lock().unwrap_or_else(|e| e.into_inner());
                            let keep = live
                                .get(&rid_check)
                                .is_some_and(|l| l.generation == gen && !l.missing_paused);
                            if !keep {
                                if let Some(l) = live.get_mut(&rid_check) {
                                    if l.watching_thread_gen == Some(gen) {
                                        l.watching_thread_gen = None;
                                        l.watching = false;
                                    }
                                }
                            }
                            keep
                        });
                    st.cancel = Some(cancel);
                }
            }
        }

        if let Some(tx) = self.raw_tx.get() {
            for (rule_id, generation) in gen_updates {
                let _ = tx.send(RawWatchMsg::SetRuleGen {
                    rule_id,
                    generation,
                });
            }
        }

        if !global_on || rules.iter().any(|rule| !rule.enabled) {
            self.flush_history();
        }

        // Sync badges AFTER releasing `self.live` so icon rendering and shell
        // notifications never block IPC status reads or watcher heartbeats.
        if let Some(ref icons) = icon_dir {
            for (folder, badge_fmt) in badge_ops {
                badge::sync_folder_badge(&folder, icons, badge_fmt.as_deref(), &tip_prefix);
            }
        }
    }

    fn on_watch_state_changed(
        self: &Arc<Self>,
        app: &AppHandle,
        rule_id: &str,
        generation: u64,
        watching: bool,
        replaced_or_deleted: bool,
    ) {
        if watching {
            // Before the rescan that follows a start.
            self.baseline_if_pending(rule_id);
        }
        let mut auto_paused_name: Option<String> = None;
        let mut new_gen: Option<u64> = None;
        let mut any_back = false;
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let Some(st) = live.get_mut(rule_id) else {
                return;
            };
            if st.generation != generation {
                return;
            }
            st.watching = watching;
            if watching {
                any_back = true;
            }
            if replaced_or_deleted {
                st.missing_paused = true;
                st.watching_thread_gen = None;
                st.generation = st.generation.wrapping_add(1);
                new_gen = Some(st.generation);
                st.job_token.cancel();
                if let Some(cancel) = st.cancel.take() {
                    cancel.cancel();
                }
                if let Some(r) = rules.iter_mut().find(|r| r.id == rule_id) {
                    r.enabled = false;
                    auto_paused_name = Some(folder_display_name(Path::new(&r.path)));
                }
            }
        }
        if let (Some(gen), Some(tx)) = (new_gen, self.raw_tx.get()) {
            let _ = tx.send(RawWatchMsg::SetRuleGen {
                rule_id: rule_id.to_string(),
                generation: gen,
            });
            let _ = tx.send(RawWatchMsg::DropRule {
                rule_id: rule_id.to_string(),
            });
        }
        if !watching {
            self.flush_history();
        }
        if auto_paused_name.is_some() {
            let _ = self.persist_rules(app);
            crate::tray::refresh(app);
        }
        if any_back {
            self.clean_pending_badges();
        }
        emit_changed(app);
        if let Some(name) = auto_paused_name {
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Warning,
                    title: name,
                    body: tr("autoConvert.pausedDeleted", &[]),
                },
            );
        }
    }

    fn on_file_settled(self: &Arc<Self>, app: Option<&AppHandle>, settled: SettledFile) {
        if self.quitting.load(Ordering::Relaxed) || !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(rule) = ({
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            rules
                .iter()
                .find(|r| r.id == settled.rule_id && r.enabled)
                .cloned()
        }) else {
            return;
        };

        let Some(file_name) = settled.path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let file_key = file_name.to_lowercase();

        // Our own outputs, and below files already in the target format, are
        // recorded as handled: otherwise changing only the target format makes
        // the next start convert them (and recycle them).
        if is_self_produced(&settled.path, settled.stamp) {
            self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Converted);
            return;
        }
        let input_ext = settled
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(canonical_ext)
            .unwrap_or_default();

        // Handled before: this exact file, or the same file under an old name
        // (renamed in the folder, hidden, or downloaded from the cloud since).
        let had_stamp = {
            let folder = settled.path.parent().map(Path::to_path_buf);
            let exists = |key: &str| folder.as_ref().is_some_and(|f| f.join(key).exists());
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            match store.classify(&rule.id, &file_key, settled.stamp, exists) {
                Seen::Same
                    if store.waits_for_ffmpeg(&rule.id, &file_key)
                        && crate::core::handlers::video::ffmpeg::locate().is_some() =>
                {
                    true
                }
                Seen::Same => return,
                Seen::Renamed { from } => {
                    if store.rename(&rule.id, &from, file_key) {
                        self.history_changed(&mut store);
                    }
                    return;
                }
                Seen::Changed => true,
                Seen::New => false,
            }
        };

        // A file the app cannot convert is recorded as skipped, so a format a
        // later version learns to read never converts (or recycles) it on
        // that version's first start. "Convert existing files" clears it.
        let sniffed = try_sniff_file(&settled.path);
        let content = match sniffed {
            Ok(Some(c)) => c,
            unknown => {
                // Non-media files (`.txt`, `.zip`) are skipped silently. A file
                // whose extension claims a routable format for `rule.target_format`
                // but failed sniffing is damaged: record once and report in batch.
                let mp4_to_m4a_ext = input_ext == "mp4" && rule.target_format == "m4a";
                let damaged = !input_ext.is_empty()
                    && (mp4_to_m4a_ext || !same_format(&input_ext, &rule.target_format))
                    && self
                        .rename_convert
                        .can_route(&input_ext, &rule.target_format);
                // A file that could not be opened at all is not recorded: it
                // is tried again on the next scan.
                if damaged || unknown.is_ok() {
                    self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Failed);
                }
                if damaged {
                    if let Some(app) = app {
                        self.record_batch_event(app, &rule, |b| b.counts.failed += 1);
                    }
                }
                return;
            }
        };

        let mp4_to_m4a = content == "mp4" && input_ext == "mp4" && rule.target_format == "m4a";
        if !mp4_to_m4a && same_format(content, &rule.target_format) {
            self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Converted);
            return;
        }
        if !self.rename_convert.can_route(content, &rule.target_format) {
            self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Failed);
            return;
        }

        // Stateless cold-start fallback (initial scan / manual rescan only): if
        // watch-state.json had no entry for this kept original and a distinct
        // `<stem>.<target>` already sits next to it with an equal-or-newer mtime,
        // seed its stamp instead of making `(2)`. Never run on live Explorer drops
        // (which preserve older backup `mtime`s).
        if settled.cold_start && !had_stamp && !rule.recycle_original && !rule.overwrite {
            let candidate = settled.path.with_extension(&rule.target_format);
            if !same_folder_path(
                &candidate.to_string_lossy(),
                &settled.path.to_string_lossy(),
            ) {
                if let (Ok(in_m), Ok(out_m)) = (
                    std::fs::metadata(&settled.path).and_then(|m| m.modified()),
                    std::fs::metadata(&candidate).and_then(|m| m.modified()),
                ) {
                    if out_m >= in_m {
                        self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Converted);
                        return;
                    }
                }
            }
        }

        if !rule.allow_large && large_input(&settled.path).is_some() {
            self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::SkippedLarge);
            if let Some(app) = app {
                self.record_batch_event(app, &rule, |b| b.large += 1);
            }
            return;
        }

        let Some(claim) = self.rename_convert.claim(&settled.path) else {
            // An earlier conversion on this path is still finishing (e.g. rapid
            // second `Ctrl+S`): re-queue with a short delay instead of dropping.
            if let Some(tx) = self.raw_tx.get() {
                let _ = tx.send(RawWatchMsg::Arrival {
                    rule_id: rule.id,
                    generation: None,
                    path: settled.path,
                    cold_start: false,
                    delay: Some(Duration::from_millis(450)),
                });
            }
            return;
        };

        let root_tok = self.root_token();
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let entry = live
                .entry(rule.id.clone())
                .or_insert_with(|| LiveRule::new(&root_tok));
            if entry.missing_paused {
                return;
            }
            entry.active_jobs += 1;
        }
        if let Some(app) = app {
            emit_changed(app);
        }

        let guard = ActiveJobGuard {
            wf: Arc::clone(self),
            rule_id: rule.id.clone(),
            app: app.cloned(),
        };
        let task = WatchTask {
            rule_id: rule.id,
            path: settled.path,
            stamp: settled.stamp,
            claim,
            _job_guard: guard,
        };
        let run: queue::Run<WatchTask> = {
            let (this, app) = (Arc::clone(self), app.cloned());
            Arc::new(move |t| this.execute_watch_task(app.as_ref(), t))
        };
        if let Err(task) = self.queue.push(task, &run, &queue::spawn_thread) {
            // Queue full (or no worker could start): never drop the file.
            // Back into the settle list; dropping `task` releases its claim
            // and job count.
            let WatchTask { rule_id, path, .. } = task;
            if let Some(tx) = self.raw_tx.get() {
                let _ = tx.send(RawWatchMsg::Arrival {
                    rule_id,
                    generation: None,
                    path,
                    cold_start: settled.cold_start,
                    delay: Some(QUEUE_FULL_RETRY),
                });
            }
        }
    }

    /// A watcher found its folder at a new path (it, or a folder above it,
    /// was renamed or moved, maybe while the app was closed).
    fn on_watch_moved(
        self: &Arc<Self>,
        app: &AppHandle,
        rule_id: &str,
        generation: u64,
        from: &Path,
        to: &Path,
    ) {
        let current = {
            let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            live.get(rule_id)
                .is_some_and(|l| l.generation == generation)
        };
        if current {
            self.on_directory_renamed(app, from, to);
        }
    }

    fn live_rule_and_token(&self, rule_id: &str) -> Option<(WatchFolderRule, CancellationToken)> {
        let rule = {
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            rules
                .iter()
                .find(|r| r.id == rule_id && r.enabled)
                .cloned()?
        };
        let root_tok = self.root_token();
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let st = live
            .entry(rule.id.clone())
            .or_insert_with(|| LiveRule::new(&root_tok));
        if st.missing_paused {
            return None;
        }
        if st.job_token.is_cancelled() && !root_tok.is_cancelled() {
            st.job_token = root_tok.child_token();
        }
        Some((rule, st.job_token.child_token()))
    }

    fn execute_watch_task(self: &Arc<Self>, app: Option<&AppHandle>, task: WatchTask) {
        let WatchTask {
            rule_id,
            path,
            stamp,
            claim,
            _job_guard,
        } = task;
        let _claim = claim;

        if self.quitting.load(Ordering::Relaxed) || !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some((rule, job_token)) = self.live_rule_and_token(&rule_id) else {
            return;
        };

        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let file_key = file_name.to_lowercase();

        // Re-verify source stamp before acquiring slots: if the file was modified
        // or replaced while queued, re-queue through `on_file_settled` so size and
        // format checks run against the new bytes.
        let Some(pre_stamp) = safe_source_stamp(&path) else {
            return;
        };
        if pre_stamp != stamp {
            if let Some(tx) = self.raw_tx.get() {
                let _ = tx.send(RawWatchMsg::Arrival {
                    rule_id,
                    generation: None,
                    path,
                    cold_start: false,
                    delay: Some(Duration::from_millis(300)),
                });
            }
            return;
        }

        let Some(pre_content) = sniff_file(&path) else {
            return;
        };
        let pre_source = self.rename_convert.canonical(pre_content);
        let pre_family = self.registry.resolve_family(&pre_source);
        let uses_ffmpeg = pre_family == AssetFamily::Video
            || self.registry.needs_ffmpeg(&pre_family, &rule.target_format);

        let stop = || {
            self.quitting.load(Ordering::Relaxed)
                || !self.enabled.load(Ordering::Relaxed)
                || job_token.is_cancelled()
        };

        // Acquire `ffmpeg_slots(1)` BEFORE `rename_convert.slots` so queued videos
        // never starve concurrent image/audio conversions or Explorer F2 renames.
        let _ff_slot = uses_ffmpeg.then(|| self.ffmpeg_slots.take(stop));
        if stop() {
            if let Some(app) = app {
                self.record_batch_event(app, &rule, |b| b.counts.stopped += 1);
            }
            return;
        }
        let _slot = self.rename_convert.slots.take(stop);
        if stop() {
            if let Some(app) = app {
                self.record_batch_event(app, &rule, |b| b.counts.stopped += 1);
            }
            return;
        }

        // Refresh live rule once more after waiting on worker slots so toggling
        // `recycle_original` / `overwrite` mid-burst takes immediate effect.
        let Some((live_rule, active_token)) = self.live_rule_and_token(&rule_id) else {
            return;
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.convert_single(&live_rule, &path, stamp, active_token)
        }))
        .unwrap_or_else(|_| {
            Err(AppError::Internal(
                "Unexpected decoder error while converting file".into(),
            ))
        });

        match res {
            Ok(Some((out_path, recycled))) => {
                let out_name = out_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                // The output is recorded with the result, not left to its own
                // file event: quitting before that event would make it look
                // new on the next start (and a new target would convert it).
                let mut handled = Vec::new();
                if !live_rule.recycle_original || !recycled {
                    handled.push((file_key, stamp));
                }
                let in_folder = out_path
                    .parent()
                    .is_some_and(|p| same_folder_path(&p.to_string_lossy(), &live_rule.path));
                if let Some(out_stamp) = in_folder.then(|| safe_source_stamp(&out_path)).flatten() {
                    handled.push((out_name.to_lowercase(), out_stamp));
                }
                self.record_converted(&live_rule.id, handled);
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| {
                        b.counts.done += 1;
                        if live_rule.recycle_original && !recycled {
                            b.counts.not_binned += 1;
                        }
                        if b.counts.done == 1 {
                            b.single_pair = Some((file_name, out_name));
                        } else {
                            b.single_pair = None;
                        }
                    });
                }
            }
            Ok(None) => {
                // File changed while waiting on slots; re-queue cleanly.
                if let Some(tx) = self.raw_tx.get() {
                    let _ = tx.send(RawWatchMsg::Arrival {
                        rule_id: live_rule.id,
                        generation: None,
                        path,
                        cold_start: false,
                        delay: Some(Duration::from_millis(300)),
                    });
                }
            }
            Err(AppError::Cancelled) => {
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| b.counts.stopped += 1);
                }
            }
            Err(AppError::ConsentRequired { .. }) => {
                self.record_stamp(&live_rule.id, file_key, stamp, StampKind::SkippedLarge);
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| b.large += 1);
                }
            }
            Err(ref e) if needs_ffmpeg(e) => {
                // Remembered, so the same video is not tried (and the
                // FFmpeg page not opened) again and again; tried again once
                // FFmpeg is installed.
                self.record_needs_ffmpeg(&live_rule.id, file_key, stamp);
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| b.counts.no_ffmpeg += 1);
                }
            }
            Err(AppError::IcoTooLarge { width, height, max }) => {
                self.record_stamp(&live_rule.id, file_key, stamp, StampKind::Failed);
                if let Some(app) = app {
                    let reason = tr(
                        "autoConvert.icoTooLarge",
                        &[
                            ("name", &file_name),
                            ("width", &width.to_string()),
                            ("height", &height.to_string()),
                            ("max", &max.to_string()),
                        ],
                    );
                    self.record_batch_event(app, &live_rule, |b| {
                        b.counts.failed += 1;
                        if b.first_error.is_none() {
                            b.first_error = Some(reason);
                        }
                    });
                }
            }
            Err(AppError::Io(_)) => {
                // Transient I/O contention: report in batch without permanently
                // poisoning the stamp so a retry or rescan can still convert it.
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| b.counts.failed += 1);
                }
            }
            Err(_) => {
                self.record_stamp(&live_rule.id, file_key, stamp, StampKind::Failed);
                if let Some(app) = app {
                    self.record_batch_event(app, &live_rule, |b| b.counts.failed += 1);
                }
            }
        }
    }

    fn convert_single(
        &self,
        rule: &WatchFolderRule,
        input_path: &Path,
        expected_stamp: SourceStamp,
        token: CancellationToken,
    ) -> Result<Option<(PathBuf, bool)>, AppError> {
        let Some(cur_stamp) = safe_source_stamp(input_path) else {
            return Ok(None);
        };
        if cur_stamp != expected_stamp {
            return Ok(None);
        }
        if !rule.allow_large {
            if let Some(bytes) = large_input(input_path) {
                return Err(AppError::ConsentRequired { bytes });
            }
        }
        let admitted_id = apply::capture_identity(input_path)
            .ok_or_else(|| AppError::Io("Could not verify input file identity".into()))?;
        let content = sniff_file(input_path)
            .ok_or_else(|| AppError::Validate("Input file is no longer readable".into()))?;
        let source = self.rename_convert.canonical(content);
        let family = self.registry.resolve_family(&source);
        if token.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let parent = input_path
            .parent()
            .ok_or_else(|| AppError::Validate("Input file has no parent folder".into()))?;

        // Audio/Video validators inspect the input path's extension (`memo.m4a`
        // with `ftypisom` sniffs as `mp4`; WhatsApp `.ogg` Opus sniffs as `opus`).
        // Stage a zero-copy hardlink `src.<canonical>` inside a hidden scratch
        // workspace whenever the filename extension differs from `source`.
        let raw_ext = input_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut _src_stage: Option<zero_fs::TempWorkspace> = None;
        let effective_input: PathBuf = if raw_ext == source {
            input_path.to_path_buf()
        } else {
            let ws = zero_fs::TempWorkspace::create(parent)
                .map_err(|e| AppError::Io(format!("Could not stage input view: {e}")))?;
            let staged_in = ws.path().join(format!("src.{source}"));
            if std::fs::hard_link(input_path, &staged_in).is_err() {
                std::fs::copy(input_path, &staged_in)
                    .map_err(|e| AppError::Io(format!("Could not read input file: {e}")))?;
            }
            _src_stage = Some(ws);
            staged_in
        };

        let base_out = input_path.with_extension(&rule.target_format);
        let same_as_input =
            same_folder_path(&base_out.to_string_lossy(), &input_path.to_string_lossy());
        let (mut final_path, mut _out_claim) =
            self.reserve_output_path(&base_out, rule.overwrite, same_as_input);
        let clobber = rule.overwrite
            && !same_as_input
            && same_folder_path(&final_path.to_string_lossy(), &base_out.to_string_lossy());

        let mut opts = rule.options.clone();
        opts.insert("overwrite".into(), clobber.into());
        opts.insert("confirm_large".into(), rule.allow_large.into());

        let mut req = ConversionRequest {
            family: family.clone(),
            input_path: effective_input.to_string_lossy().into_owned(),
            output_path: final_path.to_string_lossy().into_owned(),
            output_root: parent.to_string_lossy().into_owned(),
            output_format: OutputFormat(rule.target_format.clone()),
            options: serde_json::Value::Object(opts),
        };

        self.registry.validate(family, &req)?;

        let ctx = ExecContext {
            token: Some(token),
            progress: None,
        };
        let conv = match convert(&self.registry, &req, &ctx) {
            Err(AppError::Io(_)) if !clobber && final_path.exists() => {
                let (next_path, next_claim) =
                    self.reserve_output_path(&base_out, false, same_as_input);
                final_path = next_path;
                _out_claim = next_claim;
                req.output_path = final_path.to_string_lossy().into_owned();
                convert(&self.registry, &req, &ctx)?
            }
            other => other?,
        };
        if !conv.success {
            return Err(AppError::Execute(conv.message));
        }
        record_self_produced(&final_path, &final_path);
        // Drop the temporary input hardlink before moving the original to the
        // Recycle Bin so our own staged link never holds a reference or alters link count.
        drop(_src_stage);

        let distinct_output =
            !same_folder_path(&final_path.to_string_lossy(), &input_path.to_string_lossy());
        let mut recycled = false;
        if rule.recycle_original && distinct_output && final_path.is_file() {
            recycled = recycle_source(input_path, || {
                apply::matches_identity(input_path, admitted_id)
            });
        }
        #[cfg(not(test))]
        badge::notify_watch_output(&final_path, recycled.then_some(input_path));
        Ok(Some((final_path, recycled)))
    }

    // One timer across all rules. A busy folder cannot push the deadline
    // back or start a second batch before the first is saved.
    fn history_changed(self: &Arc<Self>, store: &mut WatchStateStore) {
        if store.unreadable {
            return;
        }
        store.pending_results += 1;
        if store.pending_results >= HISTORY_BATCH
            || self.quitting.load(Ordering::SeqCst)
            || !self.enabled.load(Ordering::Relaxed)
        {
            self.save_pending(store);
        }
        if store.pending_results == 0 || store.flush_scheduled {
            return;
        }
        store.flush_scheduled = true;
        let weak = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(HISTORY_DELAY).await;
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(wf) = weak.upgrade() {
                    let mut store = wf.store.lock().unwrap_or_else(|e| e.into_inner());
                    store.flush_scheduled = false;
                    wf.save_pending(&mut store);
                }
            })
            .await;
        });
    }

    fn save_pending(&self, store: &mut WatchStateStore) {
        if store.pending_results != 0 {
            if let Some(sf) = self.state_file_path() {
                store.save(&sf);
            }
        }
    }

    fn flush_history(&self) {
        self.save_pending(&mut self.store.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn record_stamp(
        self: &Arc<Self>,
        rule_id: &str,
        file_key: String,
        stamp: SourceStamp,
        kind: StampKind,
    ) {
        let folder = self.rule_folder(rule_id);
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.record(rule_id, file_key, stamp, kind);
        Self::prune_if_big(&mut store, rule_id, folder.as_deref());
        self.history_changed(&mut store);
    }

    /// Records files as converted (a kept input and its output) in one save.
    fn record_converted(self: &Arc<Self>, rule_id: &str, files: Vec<(String, SourceStamp)>) {
        if files.is_empty() {
            return;
        }
        let folder = self.rule_folder(rule_id);
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        for (file_key, stamp) in files {
            store.record(rule_id, file_key, stamp, StampKind::Converted);
        }
        Self::prune_if_big(&mut store, rule_id, folder.as_deref());
        self.history_changed(&mut store);
    }

    fn record_needs_ffmpeg(self: &Arc<Self>, rule_id: &str, file_key: String, stamp: SourceStamp) {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.insert(
            rule_id,
            file_key,
            state::StampEntry {
                stamp,
                kind: StampKind::Failed,
                meta_only: false,
                needs_ffmpeg: true,
            },
        );
        self.history_changed(&mut store);
    }

    fn rule_folder(&self, rule_id: &str) -> Option<PathBuf> {
        self.rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.id == rule_id)
            .map(|r| PathBuf::from(&r.path))
    }

    /// Keeps a rule's records bounded without ever forgetting a file that is
    /// still in the folder: past [`state::PRUNE_ABOVE`] records (checked every
    /// 256 more), the records of files that are gone are dropped.
    fn prune_if_big(store: &mut WatchStateStore, rule_id: &str, folder: Option<&Path>) {
        let len = store.len(rule_id);
        if len > state::PRUNE_ABOVE && len.is_multiple_of(256) {
            if let Some(folder) = folder.filter(|f| f.is_dir()) {
                store.prune_absent(rule_id, |key| folder.join(key).exists());
            }
        }
    }

    fn decrement_active_job(&self, rule_id: &str, app: Option<&AppHandle>) {
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = live.get_mut(rule_id) {
                st.active_jobs = st.active_jobs.saturating_sub(1);
            }
        }
        if let Some(app) = app {
            emit_changed(app);
        }
    }

    fn record_batch_event(
        self: &Arc<Self>,
        app: &AppHandle,
        rule: &WatchFolderRule,
        update: impl FnOnce(&mut WatchBatch),
    ) {
        let spawn_flusher = {
            let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let batch = batches
                .entry(rule.id.clone())
                .or_insert_with(|| WatchBatch {
                    folder_name: folder_display_name(Path::new(&rule.path)),
                    target: rule.target_format.clone(),
                    keep_original: !rule.recycle_original,
                    counts: FolderCounts::default(),
                    large: 0,
                    single_pair: None,
                    first_error: None,
                    started_at: now,
                    last_activity: now,
                    flusher_running: false,
                });
            batch.last_activity = now;
            batch.target = rule.target_format.clone();
            batch.keep_original = !rule.recycle_original;
            update(batch);
            if !batch.flusher_running {
                batch.flusher_running = true;
                true
            } else {
                false
            }
        };

        if spawn_flusher {
            let this = Arc::clone(self);
            let app = app.clone();
            let rid = rule.id.clone();
            let _ = std::thread::Builder::new()
                .name("zc-watch-card".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(250));
                    if this.quitting.load(Ordering::Relaxed) {
                        break;
                    }
                    let active = this
                        .live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&rid)
                        .map_or(0, |l| l.active_jobs);
                    if active > 0 {
                        continue;
                    }
                    let ready = {
                        let mut batches = this.batches.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(b) = batches.get(&rid) else {
                            break;
                        };
                        if b.last_activity.elapsed() < BATCH_QUIET_GAP {
                            continue;
                        }
                        batches.remove(&rid)
                    };
                    if let Some(batch) = ready {
                        // The FFmpeg page opens once per folder per session,
                        // not after every batch with a video.
                        let open_video = batch.counts.no_ffmpeg > 0
                            && this
                                .ffmpeg_prompted
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(rid.clone());
                        show_watch_batch_card(&app, batch, open_video);
                    }
                    break;
                });
        }
    }

    pub fn shut_down(&self, max: Duration) {
        self.quitting.store(true, Ordering::SeqCst);
        self.shutdown_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        let mut gen_updates = Vec::new();
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            for (rid, st) in live.iter_mut() {
                st.watching = false;
                st.watching_thread_gen = None;
                st.generation = st.generation.wrapping_add(1);
                gen_updates.push((rid.clone(), st.generation));
                st.job_token.cancel();
                if let Some(cancel) = st.cancel.take() {
                    cancel.cancel();
                }
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            for (rule_id, generation) in gen_updates {
                let _ = tx.send(RawWatchMsg::SetRuleGen {
                    rule_id,
                    generation,
                });
            }
        }
        drop(self.queue.drain());

        let deadline = Instant::now() + max;
        while Instant::now() < deadline {
            let busy = self
                .live
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .any(|l| l.active_jobs > 0);
            if !busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        self.flush_history();
    }

    pub fn resume(self: &Arc<Self>, app: Option<&AppHandle>) {
        let fresh = CancellationToken::new();
        *self
            .shutdown_token
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = fresh.clone();
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            for st in live.values_mut() {
                st.job_token = fresh.child_token();
            }
        }
        self.quitting.store(false, Ordering::SeqCst);
        self.reconcile_watchers_and_badges(app);
    }
}

/// Which records an edit of `prev` into `rule` forgets: all of them, the
/// failed and skipped ones, or the over-100 MB ones. A new target alone
/// forgets nothing: the files already in the folder stay handled (they used
/// to convert, and be recycled, on the next start) until "Convert existing
/// files now".
fn records_to_forget(
    prev: &WatchFolderRule,
    rule: &WatchFolderRule,
    path_changed: bool,
    convert_existing: bool,
) -> (bool, bool) {
    if path_changed || convert_existing {
        return (true, false);
    }
    // An option edit (quality, size) keeps every record, failed and skipped
    // files too: "Convert existing files now" or a change to the file itself
    // tries them again, an option edit alone never does.
    (false, !prev.allow_large && rule.allow_large)
}

/// Pauses every rule except the one for `folder` (found by path, old path
/// or folder id).
fn pause_other_rules(
    rules: &mut [WatchFolderRule],
    folder: &Path,
    renamed_from: Option<&Path>,
    dir_id: Option<(u32, u64)>,
) {
    let folder_s = folder.to_string_lossy();
    let old_s = renamed_from.map(|p| p.to_string_lossy().into_owned());
    for r in rules.iter_mut() {
        let this_one = same_folder_path(&r.path, &folder_s)
            || old_s
                .as_deref()
                .is_some_and(|o| same_folder_path(&r.path, o))
            || (dir_id.is_some_and(|(v, i)| v != 0 && i != 0) && r.dir_id == dir_id);
        if !this_one {
            r.enabled = false;
        }
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else {
        format!("{secs:.1} s")
    }
}

fn show_watch_batch_card(app: &AppHandle, b: WatchBatch, open_video: bool) {
    let total_events =
        b.counts.done + b.counts.failed + b.counts.no_ffmpeg + b.counts.stopped + b.large;
    if total_events == 0 {
        return;
    }
    if open_video {
        crate::tray::open_settings(app, "video");
    }
    let elapsed = b.started_at.elapsed();
    if b.counts.done == 1
        && b.counts.failed == 0
        && b.counts.no_ffmpeg == 0
        && b.counts.stopped == 0
        && b.large == 0
    {
        if let Some((from, to)) = b.single_pair {
            let bin = tr(
                if b.keep_original {
                    "rename.keptOriginal"
                } else if b.counts.not_binned == 0 {
                    "rename.inBin"
                } else {
                    "rename.notBinned"
                },
                &[],
            );
            let time = format_elapsed(elapsed);
            let body = join_sentences(&[tr("rename.converted", &[("time", &time)]), bin]);
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Success,
                    title: format!("{} · {from} → {to}", b.folder_name),
                    body,
                },
            );
            return;
        }
    }

    let n = |v: usize| v.to_string();
    let mut parts = Vec::new();
    if b.counts.done > 0 || (b.counts.failed > 0 && b.first_error.is_none()) {
        parts.push(tr_n(
            "rename.folderConverted",
            b.counts.done as u64,
            &[("time", &format_elapsed(elapsed))],
        ));
    }
    if b.counts.done > 0 {
        if b.keep_original {
            parts.push(tr("rename.originalsKept", &[]));
        } else if b.counts.not_binned == 0 {
            parts.push(tr("rename.originalsBin", &[]));
        } else {
            parts.push(tr_n(
                "rename.notBinnedMany",
                b.counts.not_binned as u64,
                &[],
            ));
        }
    }
    if let Some(detail) = b.first_error {
        parts.push(detail);
        if b.counts.failed > 1 {
            parts.push(tr("rename.folderFailed", &[("count", &n(b.counts.failed))]));
        }
    } else if b.counts.failed > 0 {
        parts.push(tr("rename.folderFailed", &[("count", &n(b.counts.failed))]));
    }
    if b.counts.stopped > 0 {
        parts.push(tr(
            "autoConvert.folderStopped",
            &[("count", &n(b.counts.stopped))],
        ));
    }
    if b.counts.no_ffmpeg > 0 {
        parts.push(tr(
            "autoConvert.folderNoFfmpeg",
            &[("count", &n(b.counts.no_ffmpeg))],
        ));
    }
    if b.large > 0 {
        parts.push(tr("autoConvert.folderLarge", &[("count", &n(b.large))]));
    }
    let tone = if b.counts.failed > 0 || b.counts.no_ffmpeg > 0 || b.counts.done == 0 {
        Tone::Warning
    } else {
        Tone::Success
    };
    crate::receipt::show(
        app,
        Receipt {
            tone,
            title: format!("{} → {}", b.folder_name, b.target.to_uppercase()),
            body: join_sentences(&parts),
        },
    );
}

/// Sends `path` to the Recycle Bin, retrying briefly when Explorer's thumbnail
/// cache (`dllhost.exe`) or antivirus still holds a transient handle. Re-verifies
/// `still_same` before every attempt so a replacement file is never binned.
fn recycle_source(path: &Path, still_same: impl Fn() -> bool) -> bool {
    #[cfg(not(test))]
    {
        for attempt in 0..6 {
            if !path.exists() || !still_same() {
                return false;
            }
            if trash::delete(path).is_ok() {
                return true;
            }
            if attempt < 5 {
                std::thread::sleep(Duration::from_millis(120));
            }
        }
        false
    }
    #[cfg(test)]
    {
        still_same() && std::fs::remove_file(path).is_ok()
    }
}

/// Lexical path normalization (`..` / `.` collapsed, verbatim `\\?\` stripped)
/// used when canonicalizing a valid folder whose drive is temporarily offline.
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let stripped = strip_verbatim_str(&path.to_string_lossy());
    let mut out = PathBuf::new();
    for comp in Path::new(&stripped).components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = out
                    .components()
                    .next_back()
                    .is_some_and(|c| matches!(c, Component::Normal(_)));
                if can_pop {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Computes the relocated path of `rule_path` when `old_dir` (either the folder
/// itself or an ancestor folder) is renamed to `new_dir`.
fn relocate_under_renamed_dir(rule_path: &str, old_dir: &Path, new_dir: &Path) -> Option<PathBuf> {
    let rule_clean = strip_verbatim_str(rule_path)
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\");
    let old_clean = strip_verbatim_str(&old_dir.to_string_lossy())
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\");
    if old_clean.is_empty() {
        return None;
    }
    if rule_clean.eq_ignore_ascii_case(&old_clean) {
        return Some(new_dir.to_path_buf());
    }
    if rule_clean.len() > old_clean.len()
        && rule_clean.as_bytes().get(old_clean.len()) == Some(&b'\\')
        && rule_clean[..old_clean.len()].eq_ignore_ascii_case(&old_clean)
    {
        let rel = &rule_clean[old_clean.len() + 1..];
        return Some(new_dir.join(rel));
    }
    None
}

fn is_inside_dir(candidate: &Path, dir: &Path) -> bool {
    let c = norm_path_key(&candidate.to_string_lossy());
    let d = norm_path_key(&dir.to_string_lossy());
    !d.is_empty() && (c == d || c.starts_with(&format!("{d}\\")))
}

fn validate_configured_watch_path(path: &Path, data_dir: Option<&Path>) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(tr("autoConvert.errChooseFolder", &[]));
    }
    let canon = if path.exists() {
        dunce::canonicalize(path).unwrap_or_else(|_| normalize_lexical_path(path))
    } else {
        normalize_lexical_path(path)
    };
    if canon.parent().is_none() || canon.file_name().is_none_or(|n| n.is_empty()) {
        return Err(tr("autoConvert.errDriveRoot", &[]));
    }
    if canon
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(rename_convert::rule::is_reserved_dos_name)
    {
        return Err(tr("autoConvert.errSystemFolder", &[]));
    }

    let lower = format!(
        "{}\\",
        strip_verbatim_str(&canon.to_string_lossy()).trim_end_matches(['\\', '/'])
    )
    .replace('/', "\\")
    .to_ascii_lowercase();

    const FORBIDDEN_TREES: &[&str] = &[
        "\\windows\\",
        "\\program files",
        "\\programdata\\",
        "\\appdata\\",
        "\\$recycle.bin\\",
        "\\system volume information\\",
        "\\.git\\",
        "\\node_modules\\",
    ];
    if FORBIDDEN_TREES.iter().any(|s| lower.contains(s)) {
        return Err(tr("autoConvert.errSystemFolder", &[]));
    }

    if let Some(dd) = data_dir {
        let dd_canon = dunce::canonicalize(dd).unwrap_or_else(|_| normalize_lexical_path(dd));
        if is_inside_dir(&canon, &dd_canon) {
            return Err(tr("autoConvert.errSystemFolder", &[]));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let exe_canon =
                dunce::canonicalize(exe_dir).unwrap_or_else(|_| normalize_lexical_path(exe_dir));
            // Only guard install dirs outside temp/target test runners: in production
            // ZeroConverter's install dir holds the binary and license files.
            let exe_lower = exe_canon.to_string_lossy().to_ascii_lowercase();
            if !exe_lower.contains("\\temp\\") && is_inside_dir(&canon, &exe_canon) {
                return Err(tr("autoConvert.errSystemFolder", &[]));
            }
        }
    }

    let mut bare_roots: Vec<PathBuf> = watch::user_folders()
        .into_iter()
        .chain(watch::desktop_folders())
        .collect();
    for env_key in [
        "USERPROFILE",
        "PUBLIC",
        "OneDrive",
        "OneDriveConsumer",
        "OneDriveCommercial",
    ] {
        if let Some(val) = std::env::var_os(env_key) {
            if !val.is_empty() {
                let p = PathBuf::from(val);
                if env_key == "USERPROFILE" {
                    if let Some(users_parent) = p.parent() {
                        bare_roots.push(users_parent.to_path_buf());
                    }
                }
                bare_roots.push(p);
            }
        }
    }

    for root in bare_roots {
        let r_canon = if root.exists() {
            dunce::canonicalize(&root).unwrap_or_else(|_| normalize_lexical_path(&root))
        } else {
            normalize_lexical_path(&root)
        };
        if same_folder_path(&canon.to_string_lossy(), &r_canon.to_string_lossy()) {
            return Err(tr("autoConvert.errKnownFolder", &[]));
        }
    }
    Ok(canon)
}

pub fn validate_watch_folder_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(tr("autoConvert.errChooseFolder", &[]));
    }
    validate_configured_watch_path(path, None)
}

pub fn same_folder_path(a: &str, b: &str) -> bool {
    norm_path_key(a) == norm_path_key(b)
}

fn folder_display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn emit_changed(app: &AppHandle) {
    #[cfg(not(test))]
    {
        use tauri::Emitter;
        let _ = app.emit_to("main", "watch-folders://changed", ());
    }
    #[cfg(test)]
    let _ = app;
}

pub fn state(app: &AppHandle) -> Arc<WatchFolders> {
    app.state::<Arc<WatchFolders>>().inner().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_harness() -> (Arc<WatchFolders>, tempfile::TempDir) {
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::new(registry, rc);
        let data_dir = tempfile::tempdir().unwrap();
        wf.set_data_dir(data_dir.path().to_path_buf());
        (wf, data_dir)
    }

    fn make_task(
        wf: &Arc<WatchFolders>,
        rule_id: &str,
        path: PathBuf,
        stamp: SourceStamp,
    ) -> WatchTask {
        let claim = wf.rename_convert.claim(&path).unwrap();
        {
            let root_tok = wf.root_token();
            let mut live = wf.live.lock().unwrap();
            live.entry(rule_id.to_string())
                .or_insert_with(|| LiveRule::new(&root_tok))
                .active_jobs += 1;
        }
        WatchTask {
            rule_id: rule_id.to_string(),
            path,
            stamp,
            claim,
            _job_guard: ActiveJobGuard {
                wf: Arc::clone(wf),
                rule_id: rule_id.to_string(),
                app: None,
            },
        }
    }

    fn write_tiny_png(path: &Path, color: [u8; 4]) {
        let mut img = image::RgbaImage::new(8, 8);
        for px in img.pixels_mut() {
            *px = image::Rgba(color);
        }
        img.save_with_format(path, image::ImageFormat::Png).unwrap();
    }

    #[test]
    fn guardrails_reject_drive_roots_system_appdata_and_bare_known_folders() {
        #[cfg(windows)]
        {
            assert!(validate_watch_folder_path(Path::new(r"C:\")).is_err());
            assert!(validate_watch_folder_path(Path::new(r"C:\Windows")).is_err());
            assert!(
                validate_configured_watch_path(
                    Path::new(r"C:\Users\me\AppData\Local\ZeroConverter\folder-icons"),
                    None
                )
                .is_err(),
                "AppData must be rejected even when validated lexically"
            );
            assert!(
                validate_configured_watch_path(Path::new(r"C:\Users\me\Desktop\CON"), None)
                    .is_err(),
                "Reserved DOS folder name must be rejected"
            );
            for known in watch::user_folders() {
                if known.is_dir() {
                    assert!(
                        validate_watch_folder_path(&known).is_err(),
                        "bare known folder {:?} must be rejected",
                        known
                    );
                }
            }
            if let Some(profile) = std::env::var_os("USERPROFILE") {
                let p = PathBuf::from(profile);
                if p.is_dir() {
                    assert!(validate_watch_folder_path(&p).is_err());
                }
            }
        }
        let sub = non_appdata_tempdir();
        let nested = sub.path().join("MyDropFolder");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(validate_watch_folder_path(&nested).is_ok());
    }

    fn non_appdata_tempdir() -> tempfile::TempDir {
        // `%TEMP%` on Windows sits under `AppData\Local\Temp`, which our guardrails
        // intentionally reject. Create test user folders under `CARGO_TARGET_DIR`
        // (or the workspace target dir) outside `AppData`.
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"))
            .join("test-user-folders");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    #[test]
    fn startup_sanitizer_drops_forbidden_and_deduplicates_rules() {
        let (wf, _data) = test_harness();
        let tmp = non_appdata_tempdir();
        let valid_dir = tmp.path().join("ValidInbox");
        std::fs::create_dir_all(&valid_dir).unwrap();

        let mut bad_opts = serde_json::Map::new();
        bad_opts.insert("quality".into(), 82.into());
        bad_opts.insert("unknown_bogus_key".into(), true.into());

        let raw = vec![
            WatchFolderRule {
                id: String::new(),
                enabled: true,
                path: valid_dir.to_string_lossy().into_owned(),
                dir_id: None,
                target_format: "JPEG".into(),
                recycle_original: true,
                overwrite: false,
                allow_large: false,
                options: bad_opts,
            },
            // Duplicate path with different casing + trailing slash
            WatchFolderRule {
                id: "dup".into(),
                enabled: true,
                path: format!("{}\\", valid_dir.to_string_lossy().to_uppercase()),
                dir_id: None,
                target_format: "png".into(),
                recycle_original: false,
                overwrite: false,
                allow_large: false,
                options: serde_json::Map::new(),
            },
            // Forbidden AppData path
            WatchFolderRule {
                id: "evil".into(),
                enabled: true,
                path: r"C:\Users\pc\AppData\Local\Temp\Icons".into(),
                dir_id: None,
                target_format: "webp".into(),
                recycle_original: true,
                overwrite: false,
                allow_large: false,
                options: serde_json::Map::new(),
            },
            // Unsupported format
            WatchFolderRule {
                id: "badfmt".into(),
                enabled: true,
                path: tmp.path().join("Other").to_string_lossy().into_owned(),
                dir_id: None,
                target_format: "exe".into(),
                recycle_original: true,
                overwrite: false,
                allow_large: false,
                options: serde_json::Map::new(),
            },
        ];

        let (cleaned, dirty) = wf.sanitize_loaded_rules(raw);
        assert!(dirty);
        assert_eq!(cleaned.len(), 1);
        assert!(!cleaned[0].id.is_empty());
        assert_eq!(cleaned[0].target_format, "jpg");
        assert!(cleaned[0].options.contains_key("quality"));
        assert!(!cleaned[0].options.contains_key("unknown_bogus_key"));
    }

    #[test]
    fn primary_family_for_pure_rust_audio_does_not_claim_ffmpeg_needed() {
        let (wf, _data) = test_harness();
        for pure_audio in ["mp3", "wav", "flac", "ogg", "aiff", "opus"] {
            assert!(
                !wf.target_may_need_ffmpeg(pure_audio),
                "{pure_audio} is encoded in pure Rust and must not claim FFmpeg needed"
            );
        }
        for ff_target in ["mp4", "mkv", "webm", "mov", "gif", "m4a", "aac"] {
            assert!(
                wf.target_may_need_ffmpeg(ff_target),
                "{ff_target} requires FFmpeg"
            );
        }
        for pure_img in ["png", "jpg", "webp", "ico", "pdf", "avif", "dds"] {
            assert!(!wf.target_may_need_ffmpeg(pure_img), "{pure_img}");
        }
    }

    #[test]
    fn baseline_existing_files_matches_safe_source_stamp_exactly() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Existing");
        std::fs::create_dir_all(&folder).unwrap();
        let png = folder.join("old.png");
        write_tiny_png(&png, [10, 20, 30, 255]);

        assert!(wf.baseline_existing_files("r-base", &folder));
        let live_stamp = safe_source_stamp(&png).unwrap();
        assert!(WatchStateStore::load(&wf.state_file_path().unwrap())
            .matches("r-base", "old.png", live_stamp));
        assert!(
            wf.store
                .lock()
                .unwrap()
                .matches("r-base", "old.png", live_stamp),
            "baselined stamp must match live probe stamp (Win32 FILETIME parity)"
        );
    }

    #[test]
    fn ancestor_relocation_rewrites_watched_subfolder_paths() {
        let relocated = relocate_under_renamed_dir(
            r"C:\Users\pc\Desktop\ProjectA\Assets\Inbox",
            Path::new(r"C:\Users\pc\Desktop\projecta"),
            Path::new(r"C:\Users\pc\Desktop\ProjectB"),
        )
        .unwrap();
        assert_eq!(
            relocated,
            PathBuf::from(r"C:\Users\pc\Desktop\ProjectB\Assets\Inbox")
        );
        assert!(
            relocate_under_renamed_dir(
                r"C:\Users\pc\Desktop\ProjectA2\Inbox",
                Path::new(r"C:\Users\pc\Desktop\ProjectA"),
                Path::new(r"C:\Users\pc\Desktop\ProjectB"),
            )
            .is_none(),
            "sibling prefix must never match"
        );
    }

    #[test]
    fn converts_settled_png_keeps_or_recycles_original_and_stays_idempotent() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Exports");
        std::fs::create_dir_all(&folder).unwrap();

        let rule = WatchFolderRule {
            id: "r1".into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(&folder),
            target_format: "webp".into(),
            recycle_original: false,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        };
        wf.rules.lock().unwrap().push(rule);

        // 1. Keep original = true: converts photo.png -> photo.webp and stamps it.
        let png = folder.join("photo.png");
        write_tiny_png(&png, [220, 40, 80, 255]);
        let stamp1 = safe_source_stamp(&png).unwrap();
        let task1 = make_task(&wf, "r1", png.clone(), stamp1);
        wf.execute_watch_task(None, task1);
        assert_eq!(wf.live.lock().unwrap().get("r1").unwrap().active_jobs, 0);

        let webp = folder.join("photo.webp");
        assert!(webp.is_file(), "webp output must be created");
        assert!(
            png.is_file(),
            "original must stay when recycle_original=false"
        );
        assert!(
            wf.store.lock().unwrap().matches("r1", "photo.png", stamp1),
            "stamp recorded so restarts do not re-convert"
        );

        // 2. Editing photo.png changes its bytes -> new stamp -> does NOT match old stamp!
        write_tiny_png(&png, [20, 180, 240, 255]);
        let stamp2 = safe_source_stamp(&png).unwrap();
        assert!(!wf.store.lock().unwrap().matches("r1", "photo.png", stamp2));

        // 3. Updating live rule recycle_original = true + overwrite = false -> creates photo (2).webp and removes png
        wf.rules.lock().unwrap()[0].recycle_original = true;
        let task2 = make_task(&wf, "r1", png.clone(), stamp2);
        wf.execute_watch_task(None, task2);
        assert!(folder.join("photo (2).webp").is_file());
        assert!(
            !png.exists(),
            "original disposed when recycle_original=true"
        );
    }

    #[test]
    fn misnamed_or_cross_extension_audio_stages_canonical_view_and_converts() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("AudioDrop");
        std::fs::create_dir_all(&folder).unwrap();

        let rule = WatchFolderRule {
            id: "r-audio".into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(&folder),
            target_format: "flac".into(),
            recycle_original: true,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        };
        wf.rules.lock().unwrap().push(rule);

        // Create a real 16-bit mono PCM WAV file saved under `.aifc` (raw ext != canonical `wav`)
        let misnamed = folder.join("clip.aifc");
        let samples = 512u32;
        let data_bytes = samples * 2;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&22_050u32.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..samples {
            let v = ((i as i16).wrapping_mul(37)) ^ 0x1234;
            wav.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&misnamed, wav).unwrap();

        let stamp = safe_source_stamp(&misnamed).unwrap();
        let task = make_task(&wf, "r-audio", misnamed.clone(), stamp);
        wf.execute_watch_task(None, task);

        assert!(
            folder.join("clip.flac").is_file(),
            "staged src.wav hardlink must allow AudioHandler to convert clip.aifc -> clip.flac"
        );
        assert!(!misnamed.exists(), "original clip.aifc recycled");
    }

    #[test]
    fn concurrent_same_stem_inputs_convert_without_output_collision() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Batch");
        std::fs::create_dir_all(&folder).unwrap();

        let rule = WatchFolderRule {
            id: "r-same-stem".into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(&folder),
            target_format: "webp".into(),
            recycle_original: true,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        };
        wf.rules.lock().unwrap().push(rule);

        let png = folder.join("ab.png");
        let jpg = folder.join("ab.jpg");
        write_tiny_png(&png, [200, 30, 60, 255]);
        image::RgbImage::from_pixel(8, 8, image::Rgb([30, 140, 220]))
            .save_with_format(&jpg, image::ImageFormat::Jpeg)
            .unwrap();

        let s_png = safe_source_stamp(&png).unwrap();
        let s_jpg = safe_source_stamp(&jpg).unwrap();
        let t_png = make_task(&wf, "r-same-stem", png.clone(), s_png);
        let t_jpg = make_task(&wf, "r-same-stem", jpg.clone(), s_jpg);

        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let wf1 = Arc::clone(&wf);
            let b1 = &barrier;
            scope.spawn(move || {
                b1.wait();
                wf1.execute_watch_task(None, t_png);
            });

            let wf2 = Arc::clone(&wf);
            let b2 = &barrier;
            scope.spawn(move || {
                b2.wait();
                wf2.execute_watch_task(None, t_jpg);
            });
        });

        assert!(
            folder.join("ab.webp").is_file(),
            "first output ab.webp must exist"
        );
        assert!(
            folder.join("ab (2).webp").is_file(),
            "second same-stem output ab (2).webp must exist without collision"
        );
        assert!(!png.exists(), "ab.png must be recycled");
        assert!(!jpg.exists(), "ab.jpg must be recycled");
        assert_eq!(
            wf.live
                .lock()
                .unwrap()
                .get("r-same-stem")
                .unwrap()
                .active_jobs,
            0
        );
    }

    fn recycling_rule(wf: &Arc<WatchFolders>, id: &str, folder: &Path) {
        wf.rules.lock().unwrap().push(WatchFolderRule {
            id: id.into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(folder),
            target_format: "webp".into(),
            recycle_original: true,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        });
    }

    fn settle_now(wf: &Arc<WatchFolders>, rule_id: &str, path: &Path) {
        let stamp = safe_source_stamp(path).unwrap();
        wf.on_file_settled(
            None,
            SettledFile {
                rule_id: rule_id.into(),
                path: path.to_path_buf(),
                stamp,
                cold_start: false,
            },
        );
    }

    fn wait_until(what: &str, ok: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ok() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(windows)]
    fn set_hidden(path: &Path, hidden: bool) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        };
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let attrs = if hidden {
            FILE_ATTRIBUTE_HIDDEN
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        unsafe { SetFileAttributesW(w.as_ptr(), attrs) };
    }

    /// Adding a folder leaves what was there alone, whatever happens to it
    /// later: renaming an old file, un-hiding it, or touching file 2,001+
    /// never converts it (with "Move to Recycle Bin" that used to bin the
    /// original). A file dropped in afterwards still converts.
    #[cfg(windows)]
    #[test]
    fn files_present_when_a_folder_is_added_are_never_converted() {
        let (wf, _data) = test_harness();
        let dir = non_appdata_tempdir();
        let folder = dir.path().join("Existing");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..2_050 {
            std::fs::write(folder.join(format!("filler{i:04}.txt")), b"x").unwrap();
        }
        let renamed_src = folder.join("zz-rename-me.png");
        write_tiny_png(&renamed_src, [1, 2, 3, 255]);
        let hidden = folder.join("zz-hidden.png");
        write_tiny_png(&hidden, [4, 5, 6, 255]);
        set_hidden(&hidden, true);
        let late = folder.join("zzz-late.png");
        write_tiny_png(&late, [7, 8, 9, 255]);

        recycling_rule(&wf, "r-old", &folder);
        wf.baseline_existing_files("r-old", &folder);

        // Every entry, the hidden one and those past 2,000 included, is known
        // from its directory entry alone.
        let listing = settle::list_dir(&folder).unwrap();
        assert!(listing.len() > 2_050);
        assert!(listing.iter().all(|e| wf.already_handled("r-old", e)));

        let renamed = folder.join("renamed.png");
        std::fs::rename(&renamed_src, &renamed).unwrap();
        settle_now(&wf, "r-old", &renamed);
        set_hidden(&hidden, false);
        settle_now(&wf, "r-old", &hidden);
        settle_now(&wf, "r-old", &late);

        // A new file in the same folder converts (and is recycled).
        let fresh = folder.join("fresh.png");
        write_tiny_png(&fresh, [9, 9, 9, 255]);
        settle_now(&wf, "r-old", &fresh);
        wait_until("the new file to convert", || {
            folder.join("fresh.webp").is_file()
        });
        wait_until("jobs to finish", || {
            wf.live
                .lock()
                .unwrap()
                .get("r-old")
                .map_or(0, |l| l.active_jobs)
                == 0
        });

        for old in [&renamed, &hidden, &late] {
            assert!(old.is_file(), "{old:?} must stay");
            assert!(
                !old.with_extension("webp").exists(),
                "{old:?} must not convert"
            );
        }
        wf.shut_down(Duration::ZERO);
        let saved = WatchStateStore::load(&wf.state_file_path().unwrap());
        assert!(
            saved.rules["r-old"].contains_key("renamed.png"),
            "the record follows the rename on disk"
        );
        assert!(saved.rules["r-old"].contains_key("fresh.webp"));
    }

    /// Updating to a version that reads HEIC never converts the HEIC photos
    /// that already sat in a watched folder (0.2.3 recorded nothing for
    /// them), while a HEIC dropped in after the start is routed and "Convert
    /// existing files" still reaches the old one. A file the app cannot
    /// convert is recorded from now on, so the next new format is safe too.
    #[cfg(feature = "heic")]
    #[test]
    fn an_update_that_reads_a_new_format_leaves_old_files_alone() {
        const HEIC_HEAD: &[u8] = b"\0\0\0\x14ftypheic\0\0\0\0mif1";
        // Queue cap 0: a routed file comes back as a delayed arrival instead
        // of being decoded, which proves the route without a real HEIC.
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::with_queue_cap(registry, rc, 0);
        let data = tempfile::tempdir().unwrap();
        wf.set_data_dir(data.path().to_path_buf());
        let (tx, rx) = std::sync::mpsc::channel();
        wf.raw_tx.set(tx).unwrap();
        wf.set_ready();

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Photos");
        std::fs::create_dir_all(&folder).unwrap();
        let old = folder.join("IMG_0001.HEIC");
        std::fs::write(&old, HEIC_HEAD).unwrap();
        let old_heif = folder.join("scan.heif");
        std::fs::write(&old_heif, HEIC_HEAD).unwrap();
        recycling_rule(&wf, "r-up", &folder);
        assert!(!wf.store.lock().unwrap().skips_recorded, "a 0.2.3 store");

        // First start of this version: the old HEICs count as handled, so the
        // start rescan never lists them.
        wf.queue_legacy_baseline();
        wf.baseline_if_pending("r-up");
        let handled = |name: &str| {
            settle::list_dir(&folder)
                .unwrap()
                .iter()
                .find(|e| e.name == name)
                .is_some_and(|e| wf.already_handled("r-up", e))
        };
        assert!(handled("IMG_0001.HEIC") && handled("scan.heif"));
        assert!(wf.store.lock().unwrap().skips_recorded);

        // Runs once: a HEIC that arrives later is not swept up by it.
        let new = folder.join("IMG_0002.heic");
        std::fs::write(&new, HEIC_HEAD).unwrap();
        wf.queue_legacy_baseline();
        wf.baseline_if_pending("r-up");
        assert!(!handled("IMG_0002.heic"));
        settle_now(&wf, "r-up", &new);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            RawWatchMsg::Arrival { path, .. } => assert_eq!(path, new),
            other => panic!("expected the new HEIC to be routed, got {other:?}"),
        }

        // A file no format claims is recorded, not just skipped.
        let notes = folder.join("notes.txt");
        std::fs::write(&notes, b"not an image").unwrap();
        settle_now(&wf, "r-up", &notes);
        assert!(handled("notes.txt"));

        // "Convert existing files" reaches the old ones again.
        wf.scan_rule_now("r-up").unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            RawWatchMsg::Rescan {
                cold_start: true,
                ..
            }
        ));
        assert!(!handled("IMG_0001.HEIC") && !handled("scan.heif") && !handled("notes.txt"));
        assert!(old.is_file() && old_heif.is_file());
    }

    /// A folder out of reach on the first start after the update (a USB
    /// drive that was out) is baselined when its watch starts later, before
    /// its rescan, instead of having its old HEICs converted then.
    #[test]
    fn an_offline_folder_is_baselined_when_it_is_back() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let online = dir.path().join("Online");
        let offline = dir.path().join("Offline");
        std::fs::create_dir_all(&online).unwrap();
        std::fs::write(online.join("a.heic"), b"x").unwrap();
        recycling_rule(&wf, "r-on", &online);
        recycling_rule(&wf, "r-off", &offline);

        wf.queue_legacy_baseline();
        wf.baseline_if_pending("r-on");
        wf.baseline_if_pending("r-off");
        assert_eq!(wf.store.lock().unwrap().baseline_pending, ["r-off"]);

        std::fs::create_dir_all(&offline).unwrap();
        std::fs::write(offline.join("b.HIF"), b"x").unwrap();
        // Saved and loaded again (the app restarted meanwhile).
        wf.set_data_dir(wf.data_dir_clone().unwrap());
        wf.queue_legacy_baseline();
        assert_eq!(wf.store.lock().unwrap().baseline_pending, ["r-off"]);
        wf.baseline_if_pending("r-off");

        let store = wf.store.lock().unwrap();
        assert!(store.baseline_pending.is_empty());
        assert!(store.rules["r-on"].contains_key("a.heic"));
        assert!(store.rules["r-off"].contains_key("b.hif"));
    }

    /// Our own outputs and files already in the target format are recorded,
    /// so a later change of target alone does not convert them on next start.
    #[test]
    fn outputs_and_target_format_files_count_as_handled() {
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::with_queue_cap(registry, rc, 0);
        let data = tempfile::tempdir().unwrap();
        wf.set_data_dir(data.path().to_path_buf());
        wf.set_ready();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Out");
        std::fs::create_dir_all(&folder).unwrap();
        recycling_rule(&wf, "r-out", &folder);
        let pixel = image::RgbaImage::new(2, 2);

        let already = folder.join("old.webp");
        pixel.save(&already).unwrap();
        settle_now(&wf, "r-out", &already);

        let output = folder.join("made.webp");
        pixel.save(&output).unwrap();
        state::record_self_produced(&output, &output);
        settle_now(&wf, "r-out", &output);

        let handled = |name: &str| {
            settle::list_dir(&folder)
                .unwrap()
                .iter()
                .find(|e| e.name == name)
                .is_some_and(|e| wf.already_handled("r-out", e))
        };
        assert!(handled("old.webp"), "a file already in the target format");
        assert!(handled("made.webp"), "our own output");
    }

    /// Changing only a folder's target format keeps its records: the files
    /// already handled are not converted (and recycled) on the next start.
    #[test]
    fn a_new_target_alone_keeps_the_records() {
        let folder = tempfile::tempdir().unwrap();
        let rule = |target: &str, allow_large: bool| WatchFolderRule {
            id: "r".into(),
            enabled: true,
            path: folder.path().to_string_lossy().into_owned(),
            dir_id: None,
            target_format: target.into(),
            recycle_original: true,
            overwrite: false,
            allow_large,
            options: serde_json::Map::new(),
        };
        let webp = rule("webp", false);
        let mut jpg = rule("jpg", false);
        jpg.options.insert("quality".into(), 80.into());
        assert_eq!(records_to_forget(&webp, &jpg, false, false), (false, false));
        assert_eq!(
            records_to_forget(&webp, &rule("jpg", true), false, false),
            (false, true)
        );
        // A quality edit keeps failed and skipped records too.
        let mut webp_q = rule("webp", false);
        webp_q.options.insert("quality".into(), 80.into());
        assert_eq!(
            records_to_forget(&webp, &webp_q, false, false),
            (false, false)
        );
        assert_eq!(records_to_forget(&webp, &jpg, true, false), (true, false));
        assert_eq!(records_to_forget(&webp, &jpg, false, true), (true, false));
    }

    /// A settled file the full conversion queue cannot take goes back to the
    /// settle list (it used to be dropped silently).
    #[test]
    fn a_full_queue_sends_the_file_back_instead_of_dropping_it() {
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::with_queue_cap(registry, rc, 0);
        let data = tempfile::tempdir().unwrap();
        wf.set_data_dir(data.path().to_path_buf());
        let (tx, rx) = std::sync::mpsc::channel();
        wf.raw_tx.set(tx).unwrap();
        assert!(!wf.queue_has_room());

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Full");
        std::fs::create_dir_all(&folder).unwrap();
        recycling_rule(&wf, "r-full", &folder);
        let png = folder.join("waiting.png");
        write_tiny_png(&png, [3, 3, 3, 255]);
        settle_now(&wf, "r-full", &png);

        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            RawWatchMsg::Arrival { path, delay, .. } => {
                assert_eq!(path, png);
                assert_eq!(delay, Some(QUEUE_FULL_RETRY));
            }
            other => panic!("expected the file back in the settle list, got {other:?}"),
        }
        assert_eq!(wf.live.lock().unwrap()["r-full"].active_jobs, 0);
        assert!(png.is_file());
    }

    /// A new `X.webp!` folder made while the master switch is off runs on
    /// its own: other folders stay paused instead of resuming.
    #[test]
    fn a_new_bang_folder_resumes_only_itself() {
        let rule = |id: &str, path: &str| WatchFolderRule {
            id: id.into(),
            path: path.into(),
            ..WatchFolderRule::default()
        };
        let mut rules = vec![
            rule("a", "D:/Photos/Paused"),
            rule("b", "D:/Photos/Old.webp!"),
            rule("c", "E:/Other"),
        ];
        pause_other_rules(
            &mut rules,
            Path::new("D:/Photos/New.webp!"),
            Some(Path::new("D:/Photos/Old.webp!")),
            None,
        );
        let enabled: Vec<bool> = rules.iter().map(|r| r.enabled).collect();
        assert_eq!(enabled, [false, true, false]);
    }

    /// A rule removed while its folder was out of reach (USB drive out)
    /// leaves a note; the badge comes off when the folder is back, unless a
    /// rule watches that folder again.
    #[test]
    fn a_badge_left_on_an_offline_folder_is_removed_when_it_is_back() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let icons = tempfile::tempdir().unwrap();
        let ico = badge::ensure_format_ico(icons.path(), "webp").unwrap();
        let away = dir.path().join("OnTheStick");
        let kept = dir.path().join("WatchedAgain");

        wf.strip_badge_or_remember(&away);
        wf.strip_badge_or_remember(&kept);
        wf.strip_badge_or_remember(&away);
        assert_eq!(wf.store.lock().unwrap().pending_badge_cleanup.len(), 2);

        // Not back yet: nothing happens, the note stays.
        wf.clean_pending_badges();
        assert_eq!(wf.store.lock().unwrap().pending_badge_cleanup.len(), 2);

        for folder in [&away, &kept] {
            std::fs::create_dir_all(folder).unwrap();
            assert!(badge::apply_desktop_ini(folder, &ico, "ZeroConverter: WEBP").unwrap());
        }
        recycling_rule(&wf, "r-again", &kept);
        wf.clean_pending_badges();
        assert!(!away.join("desktop.ini").exists(), "stale badge removed");
        assert!(
            kept.join("desktop.ini").exists(),
            "a watched folder keeps it"
        );
        assert!(wf.store.lock().unwrap().pending_badge_cleanup.is_empty());
    }

    fn quiet_harness() -> (Arc<WatchFolders>, tempfile::TempDir) {
        let (wf, data) = test_harness();
        wf.folder_badges.store(false, Ordering::Relaxed);
        (wf, data)
    }

    fn saved_rule(path: &Path) -> WatchFolderRule {
        WatchFolderRule {
            id: String::new(),
            enabled: true,
            path: path.to_string_lossy().into_owned(),
            dir_id: None,
            target_format: "webp".into(),
            recycle_original: true,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        }
    }

    /// A history file that cannot be read: every file already in a watched
    /// folder counts as handled (before and after its baseline), and the
    /// file is never saved over.
    #[test]
    fn a_lost_history_takes_the_files_already_there_as_handled() {
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::with_queue_cap(registry, rc, 0);
        let data = tempfile::tempdir().unwrap();
        let state_file = data.path().join("watch-state.json");
        std::fs::write(&state_file, b"{not json").unwrap();
        wf.set_data_dir(data.path().to_path_buf());
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Old");
        std::fs::create_dir_all(&folder).unwrap();
        write_tiny_png(&folder.join("old.png"), [9, 9, 9, 255]);
        recycling_rule(&wf, "r-lost", &folder);

        wf.queue_legacy_baseline();
        let old = || {
            settle::list_dir(&folder)
                .unwrap()
                .into_iter()
                .find(|e| e.name == "old.png")
                .unwrap()
        };
        assert!(wf.already_handled("r-lost", &old()), "before the baseline");
        wf.baseline_if_pending("r-lost");
        assert!(wf.already_handled("r-lost", &old()), "after the baseline");
        assert_eq!(std::fs::read(&state_file).unwrap(), b"{not json");
    }

    /// A rule whose removal could not be saved stays, with its records.
    #[test]
    fn a_removal_that_cannot_be_saved_keeps_the_rule_and_its_records() {
        let (wf, _data) = quiet_harness();
        let folder = non_appdata_tempdir();
        recycling_rule(&wf, "r-keep", folder.path());
        let stamp = SourceStamp {
            vol: 1,
            index: 2,
            size: 3,
            mtime: 4,
            sample_hash: 5,
        };
        wf.store
            .lock()
            .unwrap()
            .record("r-keep", "old.png".into(), stamp, StampKind::Converted);

        let failed = wf.remove_rule_with("r-keep", || Err("locked".into()));
        assert_eq!(failed, Err("locked".into()));
        assert!(wf.rule_folder("r-keep").is_some(), "the rule is back");
        assert!(wf.store.lock().unwrap().matches("r-keep", "old.png", stamp));

        wf.remove_rule_with("r-keep", || Ok(())).unwrap();
        assert!(wf.rule_folder("r-keep").is_none());
        assert_eq!(wf.store.lock().unwrap().len("r-keep"), 0);
    }

    /// An edit that cannot be saved does not take effect, and a new folder
    /// that cannot be saved is not added.
    #[test]
    fn an_edit_that_cannot_be_saved_does_not_take_effect() {
        let (wf, _data) = quiet_harness();
        let folder = non_appdata_tempdir();
        let added = wf
            .upsert_rule_with(saved_rule(folder.path()), false, || Ok(()))
            .unwrap();
        let mut paused = added.clone();
        paused.enabled = false;
        assert!(wf
            .upsert_rule_with(paused, false, || Err("locked".into()))
            .is_err());
        assert!(wf.rules.lock().unwrap()[0].enabled, "the old rule stays");

        let other = non_appdata_tempdir();
        assert!(wf
            .upsert_rule_with(saved_rule(other.path()), false, || Err("locked".into()))
            .is_err());
        assert_eq!(wf.rules.lock().unwrap().len(), 1);
    }

    /// A Settings save that arrives after its folder was removed does not
    /// bring it back, and adding a folder that already has a rule keeps
    /// that rule's choices (a paused folder stays paused).
    #[test]
    fn a_late_save_does_not_bring_back_a_removed_folder() {
        let (wf, _data) = quiet_harness();
        let folder = non_appdata_tempdir();
        let added = wf
            .upsert_rule_with(saved_rule(folder.path()), false, || Ok(()))
            .unwrap();
        let mut paused = added.clone();
        paused.enabled = false;
        paused.target_format = "png".into();
        wf.upsert_rule_with(paused, false, || Ok(())).unwrap();

        // Picked again with Add: an empty ID and the same folder.
        let again = wf
            .upsert_rule_with(saved_rule(folder.path()), false, || Ok(()))
            .unwrap();
        assert_eq!(again.id, added.id);
        assert!(!again.enabled);
        assert_eq!(again.target_format, "png");
        assert_eq!(wf.rules.lock().unwrap().len(), 1);

        let mut late = added.clone();
        late.target_format = "jpg".into();
        wf.remove_rule_with(&added.id, || Ok(())).unwrap();
        assert!(wf.upsert_rule_with(late, false, || Ok(())).is_err());
        assert!(wf.rules.lock().unwrap().is_empty());
    }

    #[test]
    fn ffmpeg_install_rescans_only_active_waiting_rules_without_clearing_history() {
        let (wf, _data) = quiet_harness();
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        wf.raw_tx.set(tx).unwrap();
        let stamp = SourceStamp {
            vol: 1,
            index: 2,
            size: 3,
            mtime: 4,
            sample_hash: 5,
        };
        for id in ["active", "paused", "offline", "other"] {
            recycling_rule(&wf, id, &dir.path().join(id));
            let mut live = LiveRule::new(&wf.root_token());
            live.watching = id != "offline";
            live.generation = 7;
            wf.live.lock().unwrap().insert(id.into(), live);
            if id != "other" {
                wf.record_needs_ffmpeg(id, "clip.mov".into(), stamp);
            }
            wf.record_stamp(id, "bad.png".into(), stamp, StampKind::Failed);
        }
        wf.rules.lock().unwrap()[1].enabled = false;
        wf.ffmpeg_installed();
        assert!(matches!(rx.try_recv(), Ok(RawWatchMsg::Rescan {
            rule_id, generation: Some(7), folder, cold_start: false
        }) if rule_id == "active" && folder == dir.path().join("active")));
        wf.enabled.store(false, Ordering::Relaxed);
        wf.ffmpeg_installed();
        assert!(rx.try_recv().is_err());
        let store = wf.store.lock().unwrap();
        assert!(store.waits_for_ffmpeg("active", "clip.mov"));
        assert!(store.matches("active", "bad.png", stamp));
    }

    #[test]
    fn history_saves_bounded_bursts_and_flushes_on_pause_and_quit() {
        let (wf, _data) = quiet_harness();
        let dir = tempfile::tempdir().unwrap();
        recycling_rule(&wf, "r", dir.path());
        let stamp = SourceStamp {
            vol: 1,
            index: 2,
            size: 3,
            mtime: 4,
            sample_hash: 5,
        };
        let path = wf.state_file_path().unwrap();
        for i in 0..HISTORY_BATCH - 1 {
            wf.record_stamp("r", format!("{i}.png"), stamp, StampKind::Failed);
        }
        assert!(!path.exists());
        wf.record_converted("r", vec![("a.png".into(), stamp), ("a.webp".into(), stamp)]);
        let saved = WatchStateStore::load(&path);
        assert_eq!(saved.len("r"), HISTORY_BATCH + 1);
        assert!(saved.matches("r", "a.png", stamp) && saved.matches("r", "a.webp", stamp));
        wf.record_stamp("r", "quiet".into(), stamp, StampKind::Failed);
        wait_until("quiet history flush", || {
            WatchStateStore::load(&path).matches("r", "quiet", stamp)
        });
        wf.record_needs_ffmpeg("r", "clip.mov".into(), stamp);
        wf.enabled.store(false, Ordering::Relaxed);
        wf.reconcile_watchers_and_badges(None);
        assert!(WatchStateStore::load(&path).waits_for_ffmpeg("r", "clip.mov"));
        wf.enabled.store(true, Ordering::Relaxed);
        wf.record_stamp("r", "last".into(), stamp, StampKind::Failed);
        wf.shut_down(Duration::ZERO);
        assert!(WatchStateStore::load(&path).matches("r", "last", stamp));
    }

    /// The output of a conversion is recorded with its result, so it is
    /// already handled even if its own file event never comes (the app quit).
    #[test]
    fn a_new_output_is_recorded_with_the_result() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Made");
        std::fs::create_dir_all(&folder).unwrap();
        recycling_rule(&wf, "r-made", &folder);
        let png = folder.join("photo.png");
        write_tiny_png(&png, [200, 10, 10, 255]);
        let stamp = safe_source_stamp(&png).unwrap();
        wf.execute_watch_task(None, make_task(&wf, "r-made", png.clone(), stamp));

        let webp = folder.join("photo.webp");
        assert!(webp.is_file() && !png.exists());
        let out = safe_source_stamp(&webp).unwrap();
        assert!(wf
            .store
            .lock()
            .unwrap()
            .matches("r-made", "photo.webp", out));
    }
}
