// ==============================================================================
// OWNERSHIP:
//   Idempotency and anti-loop state for continuous auto-convert folders:
//   - `SourceStamp`: content-aware stamp (volume, index, size, mtime, 4 KB
//     head/tail hash) persisted in `<app_data_dir>/watch-state.json` so kept
//     originals, >100 MB skipped files, and corrupt files do not re-run on app
//     restart or drive reconnect unless modified (`Ctrl+S`).
//   - `SelfProducedLedger`: short-lived process-wide ledger of files written or
//     restored by ZeroConverter itself so no watcher ever self-triggers.
// ==============================================================================
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Above this many records a rule's map is pruned of files that are no
/// longer in the folder. Records of files still present are never dropped.
pub const PRUNE_ABOVE: usize = 4_000;
const SELF_PRODUCED_CAP: usize = 4_096;
const SELF_PRODUCED_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStamp {
    pub vol: u32,
    pub index: u64,
    pub size: u64,
    pub mtime: u64,
    pub sample_hash: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampKind {
    Converted,
    Failed,
    SkippedLarge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StampEntry {
    pub stamp: SourceStamp,
    pub kind: StampKind,
    /// Recorded from directory metadata only (a file that was already in the
    /// folder when it was added: never opened, so a cloud placeholder is not
    /// downloaded). `sample_hash` is unknown; size and mtime decide.
    #[serde(default, skip_serializing_if = "is_false")]
    pub meta_only: bool,
    /// Skipped because FFmpeg is missing; tried again once it is installed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub needs_ffmpeg: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl StampEntry {
    /// Is `stamp` the file this entry was recorded for, unchanged?
    fn same_file(&self, stamp: &SourceStamp) -> bool {
        if self.meta_only {
            self.stamp.size == stamp.size && self.stamp.mtime == stamp.mtime
        } else {
            self.stamp == *stamp
        }
    }

    /// Same identity (volume + file index) and unchanged size and time: the
    /// same file under another name.
    fn same_identity(&self, stamp: &SourceStamp) -> bool {
        self.stamp.index != 0
            && self.stamp.index == stamp.index
            && self.stamp.vol == stamp.vol
            && self.same_file_ignoring_identity(stamp)
    }

    fn same_file_ignoring_identity(&self, stamp: &SourceStamp) -> bool {
        self.stamp.size == stamp.size
            && self.stamp.mtime == stamp.mtime
            && (self.meta_only || self.stamp.sample_hash == stamp.sample_hash)
    }
}

/// What the store knows about a settled file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// Handled before, unchanged.
    Same,
    /// Handled before under the name `from` (renamed in the folder).
    Renamed { from: String },
    /// A record exists for this name, but the file changed since.
    Changed,
    /// Never seen.
    New,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchStateStore {
    /// Keyed by `rule_id`, then normalized lowercase filename within the folder.
    pub rules: HashMap<String, HashMap<String, StampEntry>>,
    /// Folders whose rule was removed while they were out of reach (a USB
    /// drive that was out, a share that was down): their badge comes off
    /// when they are back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_badge_cleanup: Vec<String>,
    /// Files the app saw but could not convert are recorded too. Missing
    /// from files written by 0.2.3 and earlier, which recorded nothing for
    /// them (see `baseline_if_pending`).
    pub skips_recorded: bool,
    /// Rules from such a file whose folder has not been baselined yet (it
    /// was out of reach): done when their watch starts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub baseline_pending: Vec<String>,
}

impl WatchStateStore {
    pub fn load(state_file: &Path) -> Self {
        std::fs::read(state_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, state_file: &Path) {
        if let Some(parent) = state_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = zero_fs::save_json_atomic(state_file, self, zero_fs::SyncPolicy::Disposable);
    }

    pub fn matches(&self, rule_id: &str, file_key: &str, stamp: SourceStamp) -> bool {
        self.rules
            .get(rule_id)
            .and_then(|m| m.get(file_key))
            .is_some_and(|entry| entry.same_file(&stamp))
    }

    /// Looks `stamp` up by name first, then by identity, so an old file that
    /// was renamed in the folder is still recognised. `exists(key)` says
    /// whether a file with that recorded name is still in the folder (a
    /// record without identity only counts as renamed when its name is gone).
    pub fn classify(
        &self,
        rule_id: &str,
        file_key: &str,
        stamp: SourceStamp,
        exists: impl Fn(&str) -> bool,
    ) -> Seen {
        let Some(map) = self.rules.get(rule_id) else {
            return Seen::New;
        };
        let by_name = map.get(file_key);
        if by_name.is_some_and(|e| e.same_file(&stamp)) {
            return Seen::Same;
        }
        if let Some((from, _)) = map
            .iter()
            .find(|(k, e)| k.as_str() != file_key && e.same_identity(&stamp))
        {
            return Seen::Renamed { from: from.clone() };
        }
        if let Some((from, _)) = map.iter().find(|(k, e)| {
            k.as_str() != file_key
                && (e.stamp.index == 0 || stamp.index == 0)
                && e.same_file_ignoring_identity(&stamp)
                && !exists(k)
        }) {
            return Seen::Renamed { from: from.clone() };
        }
        if by_name.is_some() {
            Seen::Changed
        } else {
            Seen::New
        }
    }

    /// Handled already, judged from directory metadata alone (no open): a
    /// record for this name with the same size and time. A file skipped for
    /// a missing FFmpeg counts only while FFmpeg is still missing.
    pub fn handled_by_meta(
        &self,
        rule_id: &str,
        file_key: &str,
        size: u64,
        mtime: u64,
        ffmpeg_missing: impl Fn() -> bool,
    ) -> bool {
        self.rules
            .get(rule_id)
            .and_then(|m| m.get(file_key))
            .is_some_and(|e| {
                e.stamp.size == size
                    && e.stamp.mtime == mtime
                    && (!e.needs_ffmpeg || ffmpeg_missing())
            })
    }

    /// Skipped earlier because FFmpeg was missing.
    pub fn waits_for_ffmpeg(&self, rule_id: &str, file_key: &str) -> bool {
        self.rules
            .get(rule_id)
            .and_then(|m| m.get(file_key))
            .is_some_and(|e| e.needs_ffmpeg)
    }

    pub fn record(&mut self, rule_id: &str, file_key: String, stamp: SourceStamp, kind: StampKind) {
        self.insert(
            rule_id,
            file_key,
            StampEntry {
                stamp,
                kind,
                meta_only: false,
                needs_ffmpeg: false,
            },
        );
    }

    pub fn insert(&mut self, rule_id: &str, file_key: String, entry: StampEntry) {
        self.rules
            .entry(rule_id.to_string())
            .or_default()
            .insert(file_key, entry);
    }

    /// Records a file that was in the folder before the rule existed, from
    /// its directory entry alone.
    pub fn record_existing(
        &mut self,
        rule_id: &str,
        file_key: String,
        vol: u32,
        index: u64,
        size: u64,
        mtime: u64,
    ) {
        self.insert(
            rule_id,
            file_key,
            StampEntry {
                stamp: SourceStamp {
                    vol,
                    index,
                    size,
                    mtime,
                    sample_hash: 0,
                },
                kind: StampKind::Converted,
                meta_only: true,
                needs_ffmpeg: false,
            },
        );
    }

    /// Moves a record to the file's new name (renamed in the folder).
    pub fn rename(&mut self, rule_id: &str, from: &str, to: String) -> bool {
        let Some(map) = self.rules.get_mut(rule_id) else {
            return false;
        };
        match map.remove(from) {
            Some(entry) => {
                map.insert(to, entry);
                true
            }
            None => false,
        }
    }

    pub fn len(&self, rule_id: &str) -> usize {
        self.rules.get(rule_id).map_or(0, HashMap::len)
    }

    /// Drops records whose file is gone (`present(key)` is false). Never
    /// touches a record of a file that is still in the folder.
    pub fn prune_absent(&mut self, rule_id: &str, present: impl Fn(&str) -> bool) -> bool {
        let Some(map) = self.rules.get_mut(rule_id) else {
            return false;
        };
        let before = map.len();
        map.retain(|k, _| present(k));
        map.len() != before
    }

    pub fn remove_rule(&mut self, rule_id: &str) -> bool {
        self.rules.remove(rule_id).is_some()
    }

    /// Clears `Failed` and `SkippedLarge` stamps for `rule_id` while keeping
    /// `Converted` stamps so kept originals do not duplicate on option edits
    /// or manual rescans.
    pub fn clear_non_converted(&mut self, rule_id: &str) -> bool {
        let Some(map) = self.rules.get_mut(rule_id) else {
            return false;
        };
        let before = map.len();
        map.retain(|_, entry| entry.kind == StampKind::Converted);
        map.len() != before
    }

    /// Clears only `SkippedLarge` stamps when `allow_large` is turned on.
    pub fn clear_skipped_large(&mut self, rule_id: &str) -> bool {
        let Some(map) = self.rules.get_mut(rule_id) else {
            return false;
        };
        let before = map.len();
        map.retain(|_, entry| entry.kind != StampKind::SkippedLarge);
        map.len() != before
    }

    pub fn retain_rules(&mut self, valid_ids: &[String]) {
        self.rules.retain(|id, _| valid_ids.contains(id));
        self.baseline_pending.retain(|id| valid_ids.contains(id));
    }
}

/// Computes a `SourceStamp` from an already-opened file handle and its basic
/// `(vol, index, size, mtime)` metadata.
pub fn stamp_from_open_file(
    file: &mut std::fs::File,
    vol: u32,
    index: u64,
    size: u64,
    mtime: u64,
) -> Option<SourceStamp> {
    let hash = sample_hash(file, size).ok()?;
    Some(SourceStamp {
        vol,
        index,
        size,
        mtime,
        sample_hash: hash,
    })
}

/// Fast FNV-1a 64-bit hash of the first 4 KB and last 4 KB of `file`.
fn sample_hash(file: &mut std::fs::File, size: u64) -> std::io::Result<u64> {
    const CHUNK: usize = 4096;
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
    };

    file.seek(SeekFrom::Start(0))?;
    let head_len = (size as usize).min(CHUNK);
    let mut buf = vec![0u8; head_len];
    file.read_exact(&mut buf)?;
    feed(&buf);

    if size > CHUNK as u64 {
        let tail_start = size - CHUNK as u64;
        file.seek(SeekFrom::Start(tail_start))?;
        let mut tail = [0u8; CHUNK];
        file.read_exact(&mut tail)?;
        feed(&tail);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(h)
}

// ── Self-Produced File Ledger (Process-Wide Anti-Loop) ──────────────────────

struct ProducedEntry {
    at: Instant,
    file_id: Option<(u32, u64)>,
    path_key: String,
    size: Option<u64>,
}

static SELF_PRODUCED: OnceLock<Mutex<VecDeque<ProducedEntry>>> = OnceLock::new();

fn ledger() -> &'static Mutex<VecDeque<ProducedEntry>> {
    SELF_PRODUCED.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn norm_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('/', "\\").to_lowercase()
}

/// Records a file ZeroConverter is about to commit (`staged` moving to `dest`)
/// or just wrote at `dest`, so watch folders ignore ZeroConverter's own outputs.
pub fn record_self_produced(source_for_id: &Path, dest: &Path) {
    let fid = file_index_id(source_for_id).or_else(|| file_index_id(dest));
    let size = std::fs::metadata(source_for_id)
        .or_else(|_| std::fs::metadata(dest))
        .ok()
        .map(|m| m.len());
    if fid.is_none() && size.is_none() {
        return;
    }
    let now = Instant::now();
    let mut q = ledger().lock().unwrap_or_else(|e| e.into_inner());
    while q
        .front()
        .is_some_and(|e| now.saturating_duration_since(e.at) > SELF_PRODUCED_TTL)
    {
        q.pop_front();
    }
    if q.len() >= SELF_PRODUCED_CAP {
        q.pop_front();
    }
    q.push_back(ProducedEntry {
        at: now,
        file_id: fid,
        path_key: norm_path(dest),
        size,
    });
}

/// True when `path` matches a file ZeroConverter recently produced itself.
pub fn is_self_produced(path: &Path, fid: Option<(u32, u64)>, size: u64) -> bool {
    let now = Instant::now();
    let key = norm_path(path);
    let mut q = ledger().lock().unwrap_or_else(|e| e.into_inner());
    while q
        .front()
        .is_some_and(|e| now.saturating_duration_since(e.at) > SELF_PRODUCED_TTL)
    {
        q.pop_front();
    }
    q.iter().any(|e| {
        if let (Some((v1, i1)), Some((v2, i2))) = (e.file_id, fid) {
            if v1 != 0 && v1 == v2 && i1 != 0 && i1 == i2 {
                return true;
            }
        }
        e.path_key == key && e.size.is_some_and(|s| s == size)
    })
}

/// Computes a cloud-safe `SourceStamp` using the exact same Win32 `FILETIME`
/// and `(vol, index)` representation as `settle::probe_file`, without hydrating
/// OneDrive / iCloud dehydrated placeholders (`FILE_FLAG_OPEN_NO_RECALL`).
#[cfg(windows)]
pub fn safe_source_stamp(path: &Path) -> Option<SourceStamp> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_OPEN_NO_RECALL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    const CLOUD_MASK: u32 = FILE_ATTRIBUTE_OFFLINE | 0x0004_0000 | 0x0040_0000;

    let sym = std::fs::symlink_metadata(path).ok()?;
    if sym.file_type().is_symlink() || sym.is_dir() || sym.len() == 0 {
        return None;
    }
    if sym.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | CLOUD_MASK) != 0 {
        return None;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_NO_RECALL)
        .open(path)
        .ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return None;
    }
    if info.dwFileAttributes
        & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | CLOUD_MASK)
        != 0
    {
        return None;
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    if size == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let mtime = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
        | u64::from(info.ftLastWriteTime.dwLowDateTime);
    stamp_from_open_file(&mut file, info.dwVolumeSerialNumber, index, size, mtime)
}

#[cfg(not(windows))]
pub fn safe_source_stamp(path: &Path) -> Option<SourceStamp> {
    let sym = std::fs::symlink_metadata(path).ok()?;
    if sym.file_type().is_symlink() || !sym.is_file() || sym.len() == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mtime = sym
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    stamp_from_open_file(&mut file, 0, 0, sym.len(), mtime)
}

#[cfg(windows)]
pub fn file_index_id(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_NO_RECALL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL)
        .open(path)
        .ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    (ok != 0).then(|| {
        let idx = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        (info.dwVolumeSerialNumber, idx)
    })
}

#[cfg(not(windows))]
pub fn file_index_id(_path: &Path) -> Option<(u32, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_stamp_changes_when_bytes_change_and_persists_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let fpath = dir.path().join("photo.png");
        std::fs::write(&fpath, b"version-1-bytes").unwrap();
        let mut f1 = std::fs::File::open(&fpath).unwrap();
        let s1 = stamp_from_open_file(&mut f1, 1, 10, 15, 100).unwrap();
        drop(f1);

        let state_file = dir.path().join("watch-state.json");
        let mut store = WatchStateStore::default();
        store.record("rule-1", "photo.png".into(), s1, StampKind::Converted);
        store.save(&state_file);

        let loaded = WatchStateStore::load(&state_file);
        assert!(loaded.matches("rule-1", "photo.png", s1));

        std::fs::write(&fpath, b"version-2-bytes").unwrap();
        let mut f2 = std::fs::File::open(&fpath).unwrap();
        let s2 = stamp_from_open_file(&mut f2, 1, 10, 15, 100).unwrap();
        assert!(!loaded.matches("rule-1", "photo.png", s2));
    }

    #[test]
    fn self_produced_ledger_recognises_committed_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.webp");
        std::fs::write(&out, b"webpdata").unwrap();
        let fid = file_index_id(&out);
        record_self_produced(&out, &out);
        assert!(is_self_produced(&out, fid, 8));
        assert!(!is_self_produced(&dir.path().join("other.png"), None, 8));
    }

    /// A video skipped for a missing FFmpeg is remembered (so the FFmpeg
    /// page does not pop up for it batch after batch) and counts as handled
    /// only while FFmpeg is still missing.
    #[test]
    fn a_file_waiting_for_ffmpeg_is_retried_once_ffmpeg_is_there() {
        let stamp = SourceStamp {
            vol: 1,
            index: 7,
            size: 10,
            mtime: 20,
            sample_hash: 30,
        };
        let mut store = WatchStateStore::default();
        store.insert(
            "r",
            "clip.mov".into(),
            StampEntry {
                stamp,
                kind: StampKind::Failed,
                meta_only: false,
                needs_ffmpeg: true,
            },
        );
        assert!(store.waits_for_ffmpeg("r", "clip.mov"));
        assert!(store.handled_by_meta("r", "clip.mov", 10, 20, || true));
        assert!(!store.handled_by_meta("r", "clip.mov", 10, 20, || false));
        // Clearing failures ("Convert existing files now") clears it too.
        assert!(store.clear_non_converted("r"));
        assert!(!store.waits_for_ffmpeg("r", "clip.mov"));
    }
}
