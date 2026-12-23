// ==============================================================================
// OWNERSHIP:
//   The few settings the Rust side needs before any window exists
//   (the app can start hidden in the tray).
// ==============================================================================
use tauri::{AppHandle, Manager};

/// One continuous auto-convert folder rule.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WatchFolderRule {
    pub id: String,
    pub enabled: bool,
    pub path: String,
    /// NTFS `(volume_serial, dir_file_index)` captured when the rule was set,
    /// so deleting a folder and creating an unrelated one at the same path
    /// pauses the rule instead of converting files by surprise.
    pub dir_id: Option<(u32, u64)>,
    /// Canonical target format id (e.g. `"webp"`, `"png"`, `"mp3"`, `"mp4"`).
    pub target_format: String,
    /// Send the source file to the Recycle Bin once the output is verified.
    pub recycle_original: bool,
    /// Replace an existing output (`a.webp`) instead of naming `a (2).webp`.
    pub overwrite: bool,
    /// Convert inputs above 100 MB instead of skipping them.
    pub allow_large: bool,
    /// Per-folder encoder options (`quality`, `webp_mode`, `resize_mode`, ...).
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl Default for WatchFolderRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
            path: String::new(),
            dir_id: None,
            target_format: "webp".into(),
            recycle_original: false,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub rename_convert: bool,
    /// Folders the user added for rename-to-convert, on top of their own
    /// Desktop, Downloads, Documents, Pictures, Videos and Music.
    pub rename_folders: Vec<String>,
    /// Keep the original file by default on rename-to-convert (`&` reverses it).
    #[serde(default)]
    pub keep_original: bool,
    /// Master switch for continuous auto-convert folders.
    #[serde(default = "default_true")]
    pub auto_convert_folders: bool,
    /// Show the ZeroConverter badge on active auto-convert folders in Explorer.
    #[serde(default = "default_true")]
    pub folder_badges: bool,
    /// Configured continuous auto-convert folder rules.
    #[serde(default)]
    pub watch_folders: Vec<WatchFolderRule>,
    /// "Convert with ZeroConverter" in Explorer's right-click menu.
    pub context_menu: bool,
    /// The conversion wheel's global shortcuts are registered.
    pub wheel: bool,
    /// "Alt+Q": opens the wheel for the file under the pointer.
    pub wheel_files: String,
    /// "Alt+V": opens the wheel for the image on the clipboard.
    pub wheel_clipboard: String,
    /// "middle", "x1" or "x2": press it over a file. Empty for none.
    pub wheel_mouse: String,
    /// "Space" by default: press it while dragging files. Empty for none.
    pub wheel_drag_key: String,
    /// The "still running in the tray" hint was shown once.
    pub tray_hint_shown: bool,
    /// Desktop notification cards.
    pub notify: bool,
    pub notify_sound: bool,
    pub notify_sound_id: String,
    pub notify_volume: u8,
    /// Look for a new version on GitHub once a day. Nothing is downloaded
    /// until the user says yes.
    pub auto_update: bool,
    /// The language the window runs in ("en", "tr"…), as the window last said;
    /// empty until it has. The tray and the right-click menu use it at start.
    pub language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rename_convert: true,
            rename_folders: Vec::new(),
            keep_original: false,
            auto_convert_folders: true,
            folder_badges: true,
            watch_folders: Vec::new(),
            context_menu: true,
            wheel: true,
            wheel_files: "Alt+Q".into(),
            wheel_clipboard: "Alt+V".into(),
            wheel_mouse: "middle".into(),
            wheel_drag_key: "Space".into(),
            tray_hint_shown: false,
            notify: true,
            notify_sound: true,
            notify_sound_id: "silver".into(),
            notify_volume: 80,
            auto_update: true,
            language: String::new(),
        }
    }
}

fn path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("app-settings.json"))
}

/// Best-effort read for `--unregister-menu` (before a `tauri::AppHandle`
/// exists) so the uninstaller can clear Explorer folder badges.
pub fn load_for_uninstall() -> Settings {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return safe_defaults();
    };
    let p = std::path::PathBuf::from(appdata)
        .join("com.zerofoundry.zeroconverter")
        .join("app-settings.json");
    from_read(std::fs::read(p))
}

pub fn load(app: &AppHandle) -> Settings {
    match path(app) {
        Some(p) => from_read(read_patiently(|| std::fs::read(&p))),
        None => from_read(Err(std::io::Error::other("no settings folder"))),
    }
}

/// The saved settings, or `None` when there is a file that cannot be read,
/// now or as settings. For a caller that will write back what it got here:
/// `load`'s safe defaults would then replace the user's own lists.
pub fn load_saved(app: &AppHandle) -> Option<Settings> {
    let p = path(app)?;
    saved(read_patiently(|| std::fs::read(&p)))
}

fn saved(read: std::io::Result<Vec<u8>>) -> Option<Settings> {
    match read {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Settings::default()),
        Err(_) => None,
    }
}

/// No file yet: defaults. A file that cannot be read, or not as settings,
/// keeps rename-to-convert OFF, so a damaged or locked file never turns back
/// on a feature that changes the user's files.
fn from_read(read: std::io::Result<Vec<u8>>) -> Settings {
    match read {
        Ok(bytes) => parse(Some(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => parse(None),
        Err(_) => safe_defaults(),
    }
}

fn parse(bytes: Option<&[u8]>) -> Settings {
    match bytes {
        None => Settings::default(),
        Some(b) => serde_json::from_slice(b).unwrap_or_else(|_| safe_defaults()),
    }
}

/// Everything that acts on its own starts off: rename-to-convert, the
/// right-click menu, the wheel's shortcuts and the update check. The user turns back on what they
/// want; a choice they made is never undone by a damaged file.
pub(crate) fn safe_defaults() -> Settings {
    Settings {
        rename_convert: false,
        auto_convert_folders: false,
        folder_badges: false,
        watch_folders: Vec::new(),
        context_menu: false,
        wheel: false,
        auto_update: false,
        ..Settings::default()
    }
}

/// Changes and writes the settings. The error says why the change will not
/// survive a restart, for the caller to show.
pub fn save(app: &AppHandle, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let p = path(app).ok_or("The settings folder could not be found.")?;
    save_at(&p, change)
}

/// Load, change and write the file at `p`, one writer at a time: two saves
/// at once (a tray click, a window command, the update check) each keep the
/// other's change. The change closure runs inside the lock, so a caller that
/// copies its state there never writes an older copy over a newer one.
fn save_at(p: &std::path::Path, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    save_with(p, || std::fs::read(p), change)
}

/// How often a save tries to read a file that exists but cannot be read
/// now (an antivirus scan, a backup tool), and the wait between tries.
const READ_TRIES: u32 = 5;
const READ_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(60);

/// Reads the file, trying again while another program holds it.
fn read_patiently(read: impl Fn() -> std::io::Result<Vec<u8>>) -> std::io::Result<Vec<u8>> {
    let mut attempt = 1;
    loop {
        match read() {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && attempt < READ_TRIES => {
                attempt += 1;
                std::thread::sleep(READ_RETRY_WAIT);
            }
            other => return other,
        }
    }
}

fn save_with(
    p: &std::path::Path,
    read: impl Fn() -> std::io::Result<Vec<u8>>,
    change: impl FnOnce(&mut Settings),
) -> Result<(), String> {
    static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    // Only a missing file starts from defaults. A file that is there but
    // cannot be read must never be replaced by defaults: that would wipe
    // every other setting (and all auto-convert folders).
    let mut s = match read_patiently(read) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            format!("The settings file is invalid, so nothing was changed. Check the file and try again. ({e})")
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => {
            return Err(format!(
                "The settings file could not be read, so nothing was changed. Try again in a moment. ({e})"
            ));
        }
    };
    change(&mut s);
    let write = || -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        zero_fs::save_json_atomic(p, &s, zero_fs::SyncPolicy::Authoritative)
    };
    write().map_err(|e| format!("The setting could not be saved: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_uses_defaults() {
        let s = parse(None);
        assert!(s.rename_convert);
        assert!(!s.keep_original);
    }

    #[test]
    fn damaged_file_keeps_rename_convert_off() {
        let damaged = parse(Some(b"{ not json"));
        assert!(
            !damaged.rename_convert
                && !damaged.auto_convert_folders
                && !damaged.folder_badges
                && damaged.watch_folders.is_empty()
                && !damaged.context_menu
                && !damaged.wheel
                && !damaged.auto_update
                && !damaged.keep_original
        );
        assert!(!parse(Some(br#"{"rename_convert": "yes"}"#)).rename_convert);
        assert!(!parse(Some(br#"{"auto_convert_folders": "yes"}"#)).auto_convert_folders);
    }

    #[test]
    fn an_unreadable_file_keeps_rename_convert_off() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let fallback = from_read(Err(denied));
        assert!(!fallback.rename_convert);
        assert!(!fallback.auto_convert_folders);
        assert!(fallback.watch_folders.is_empty());
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let fresh = from_read(Err(missing));
        assert!(fresh.rename_convert);
        assert!(fresh.auto_convert_folders);
    }

    #[test]
    fn saved_choice_is_kept() {
        assert!(!parse(Some(br#"{"rename_convert": false}"#)).rename_convert);
        assert!(parse(Some(br#"{"notify": false}"#)).rename_convert);
    }

    /// Two writers at once (a tray click while the window saves): each
    /// keeps the other's change. A loads first and writes last; without one
    /// lock across load, change and write, B's change is lost every time.
    #[test]
    fn concurrent_saves_keep_both_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app-settings.json");
        let (loaded, go) = std::sync::mpsc::channel::<()>();
        let a = {
            let file = file.clone();
            std::thread::spawn(move || {
                save_at(&file, |s| {
                    loaded.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    s.notify = false;
                })
            })
        };
        go.recv().unwrap();
        save_at(&file, |s| s.auto_update = false).unwrap();
        a.join().unwrap().unwrap();
        let saved = from_read(std::fs::read(&file));
        assert!(!saved.notify, "A's change is kept");
        assert!(!saved.auto_update, "B's change is kept");
    }

    /// A file that exists but cannot be read right now (locked by an
    /// antivirus scan) is left as it is: the save fails instead of writing
    /// defaults over every setting and folder.
    #[test]
    fn a_locked_file_is_never_replaced_by_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app-settings.json");
        save_at(&file, |s| {
            s.notify = false;
            s.watch_folders.push(WatchFolderRule {
                id: "keep-me".into(),
                path: r"D:\Inbox".into(),
                ..WatchFolderRule::default()
            });
        })
        .unwrap();
        let tries = std::sync::atomic::AtomicU32::new(0);
        let locked = || {
            tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        assert!(save_with(&file, locked, |s| s.auto_update = false).is_err());
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), READ_TRIES);
        let saved = from_read(std::fs::read(&file));
        assert!(!saved.notify, "other settings kept");
        assert!(saved.auto_update, "the change was not written");
        assert_eq!(saved.watch_folders.len(), 1, "folders kept");

        // A lock that lifts within the retries: the save goes through.
        let n = std::sync::atomic::AtomicU32::new(0);
        let flaky = || {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                std::fs::read(&file)
            }
        };
        save_with(&file, flaky, |s| s.auto_update = false).unwrap();
        let saved = from_read(std::fs::read(&file));
        assert!(!saved.auto_update);
        assert_eq!(saved.watch_folders.len(), 1);
    }

    /// Lists read at start are written back later: an unreadable file must
    /// not look like one without folders.
    #[test]
    fn an_unreadable_file_is_told_apart_from_a_missing_one() {
        let error = |kind| Err(std::io::Error::from(kind));
        assert!(saved(error(std::io::ErrorKind::PermissionDenied)).is_none());
        assert!(saved(Ok(b"{ not json".to_vec())).is_none());
        assert!(saved(error(std::io::ErrorKind::NotFound)).is_some());
        let n = std::sync::atomic::AtomicU32::new(0);
        let held_for_a_moment = || {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                error(std::io::ErrorKind::PermissionDenied)
            } else {
                Ok(br#"{"watch_folders":[{"id":"mine"}]}"#.to_vec())
            }
        };
        let settings = saved(read_patiently(held_for_a_moment)).unwrap();
        assert_eq!(settings.watch_folders.len(), 1);
    }

    #[test]
    fn invalid_settings_survive_a_language_save() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app-settings.json");
        let original = br#"{"notify_volume":300,"watch_folders":[{"id":"keep-me"}]}"#;
        std::fs::write(&file, original).unwrap();
        assert!(save_at(&file, |s| s.language = "tr".into()).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }

    #[test]
    fn old_settings_without_keep_original_default_to_false() {
        let s = parse(Some(br#"{"rename_convert": true, "notify": false}"#));
        assert!(!s.keep_original);
        assert!(s.rename_convert);
        assert!(!s.notify);
        assert!(s.auto_convert_folders);
        assert!(s.folder_badges);
        assert!(s.watch_folders.is_empty());
        assert!(parse(Some(br#"{"keep_original": true}"#)).keep_original);
    }
}
