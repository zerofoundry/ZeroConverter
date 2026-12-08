// ==============================================================================
// OWNERSHIP:
//   Tracks short-lived file and folder renames performed by ZeroConverter
//   itself (restoring a rejected/failed rename, swapping backup/original
//   names, settling folder names) so `ReadDirectoryChangesW` echoing those
//   renames back into `RenameConvert::handle` never triggers a second
//   decision or an infinite ping-pong loop (e.g. `.ogg` <-> `.mp3` on
//   Mismatch, Unknown, or Unreadable files).
// ==============================================================================
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Long enough to absorb `ReadDirectoryChangesW` delivery lag during heavy
/// bursts, short enough never to suppress a deliberate later retry.
const TTL: Duration = Duration::from_secs(5);

/// Hard cap on pending tokens so unconsumed entries (e.g. unwatched folders)
/// can never grow unbounded.
const MAX_ENTRIES: usize = 1024;

#[derive(Default)]
pub(crate) struct SelfRenames {
    entries: HashMap<(String, String), Vec<Instant>>,
}

impl SelfRenames {
    fn key(from: &Path, to: &Path) -> Option<(String, String)> {
        let a = crate::watch_folders::norm_path_key(&from.to_string_lossy());
        let b = crate::watch_folders::norm_path_key(&to.to_string_lossy());
        if a.is_empty() || b.is_empty() || a == b {
            return None;
        }
        Some((a, b))
    }

    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, deadlines| {
            deadlines.retain(|&exp| exp > now);
            !deadlines.is_empty()
        });
    }

    fn total_tokens(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    pub(crate) fn record(&mut self, from: &Path, to: &Path, now: Instant) {
        let Some(k) = Self::key(from, to) else {
            return;
        };
        self.prune(now);
        if self.total_tokens() >= MAX_ENTRIES {
            // Drop the entry with the earliest deadline to keep memory bounded.
            if let Some(oldest_key) = self
                .entries
                .iter()
                .filter_map(|(k, v)| v.first().map(|&t| (t, k.clone())))
                .min_by_key(|(t, _)| *t)
                .map(|(_, k)| k)
            {
                if let Some(v) = self.entries.get_mut(&oldest_key) {
                    v.remove(0);
                    if v.is_empty() {
                        self.entries.remove(&oldest_key);
                    }
                }
            }
        }
        self.entries.entry(k).or_default().push(now + TTL);
    }

    pub(crate) fn cancel(&mut self, from: &Path, to: &Path) {
        let Some(k) = Self::key(from, to) else {
            return;
        };
        if let Some(v) = self.entries.get_mut(&k) {
            v.pop();
            if v.is_empty() {
                self.entries.remove(&k);
            }
        }
    }

    pub(crate) fn take(&mut self, old: &Path, new: &Path, now: Instant) -> bool {
        self.prune(now);
        let Some(k) = Self::key(old, new) else {
            return false;
        };
        let Some(v) = self.entries.get_mut(&k) else {
            return false;
        };
        if v.is_empty() {
            self.entries.remove(&k);
            return false;
        }
        v.remove(0);
        if v.is_empty() {
            self.entries.remove(&k);
        }
        true
    }
}

static SELF_RENAMES: OnceLock<Mutex<SelfRenames>> = OnceLock::new();

fn table() -> &'static Mutex<SelfRenames> {
    SELF_RENAMES.get_or_init(|| Mutex::new(SelfRenames::default()))
}

/// Renames `from` to `to` without replacing an existing target, registering
/// `(from, to)` BEFORE the OS call so the drive watcher cannot observe the
/// rename before suppression is armed. Rolls back the token if the OS call fails.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let now = Instant::now();
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(from, to, now);
    match zero_fs::rename_no_replace(from, to) {
        Ok(()) => Ok(()),
        Err(e) => {
            table()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel(from, to);
            Err(e)
        }
    }
}

/// Returns `true` and consumes one suppression token if `(old, new)` matches a
/// recent rename initiated by ZeroConverter itself.
pub(crate) fn consume(old: &Path, new: &Path) -> bool {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(old, new, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumes_recorded_direction_once_and_ignores_reverse() {
        let mut t = SelfRenames::default();
        let now = Instant::now();
        let mp3 = Path::new(r"C:\Users\me\Desktop\voice.mp3");
        let ogg = Path::new(r"C:\Users\me\Desktop\voice.ogg");

        t.record(mp3, ogg, now);
        // Reverse direction (user retrying .ogg -> .mp3) is NOT suppressed.
        assert!(!t.take(ogg, mp3, now));
        // Matching direction (case-insensitive / slash-normalized) IS consumed once.
        assert!(t.take(
            Path::new("c:/users/me/desktop/VOICE.MP3"),
            Path::new(r"C:\Users\me\Desktop\Voice.OGG"),
            now
        ));
        // Second time is no longer suppressed.
        assert!(!t.take(mp3, ogg, now));
    }

    #[test]
    fn expires_after_ttl_and_cancels_on_failed_rename() {
        let mut t = SelfRenames::default();
        let now = Instant::now();
        let a = Path::new(r"C:\a\one.mp3");
        let b = Path::new(r"C:\a\one.ogg");

        t.record(a, b, now);
        t.cancel(a, b);
        assert!(!t.take(a, b, now));

        t.record(a, b, now);
        assert!(!t.take(a, b, now + TTL + Duration::from_millis(1)));
    }

    #[test]
    fn failed_os_rename_rolls_back_suppression_token() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.mp3");
        let target = dir.path().join("missing.ogg");
        assert!(rename_no_replace(&missing, &target).is_err());
        assert!(!consume(&missing, &target));
    }

    #[test]
    fn successful_os_rename_arms_single_use_suppression() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("ping.mp3");
        let to = dir.path().join("ping.ogg");
        std::fs::write(&from, b"bytes").unwrap();
        rename_no_replace(&from, &to).unwrap();
        assert!(to.exists());
        assert!(consume(&from, &to));
        assert!(!consume(&from, &to));
    }
}
