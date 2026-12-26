// OWNERSHIP:
//   Updates. A few seconds after start (release builds, when the setting is
//   on) the app asks GitHub Releases for `latest.json`. If a newer version is
//   there it only says so. Nothing is downloaded or installed until the user
//   chooses "Download and restart" in Settings > About.
//
// NOTES:
//   The installer is checked against the public key in tauri.conf.json before
//   it runs. The check request carries nothing but the app version and
//   platform.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

/// A newer version that was found, not yet downloaded.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

impl Pending {
    pub fn version(&self) -> Option<String> {
        self.0.lock().ok()?.as_ref().map(|u| u.version.clone())
    }
}

/// Stores the result of a check: a found update replaces the waiting one, and
/// "no update" clears it, so a withdrawn release is not offered or installed
/// from a stale copy. Returns what was waiting before.
fn apply_check<T>(slot: &mut Option<T>, found: Option<T>) -> Option<T> {
    std::mem::replace(slot, found)
}

/// Lets one install run at a time; released when dropped (also on an error).
struct InstallGuard<'a>(&'a AtomicBool);

impl<'a> InstallGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Option<Self> {
        // `then`, not `then_some`: a refused guard built eagerly would be
        // dropped right away and clear the flag the first caller still holds.
        (!flag.swap(true, Ordering::SeqCst)).then(|| Self(flag))
    }
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

static INSTALLING: AtomicBool = AtomicBool::new(false);

/// How long the installer download may take. A download that stalls (the
/// plugin has no timeout of its own) would otherwise hold the install guard,
/// and every later try would hear "already being installed", until restart.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(20 * 60);

/// `work`, given up after `limit` with a message that says what to do.
async fn within<F: std::future::Future>(limit: Duration, work: F) -> Result<F::Output, String> {
    tokio::time::timeout(limit, work).await.map_err(|_| {
        format!(
            "The download did not finish in {} minutes. Check the connection and try again.",
            limit.as_secs() / 60
        )
    })
}

/// Starts the background check when the setting is on. Debug builds never check.
pub fn start(app: &AppHandle) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if cfg!(debug_assertions) || !crate::settings::load(app).auto_update {
        return;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            // Read again before every check: the user may have turned it off
            // since (also during the first 20 seconds).
            if !crate::settings::load(&app).auto_update {
                RUNNING.store(false, Ordering::SeqCst);
                return;
            }
            let _ = check(&app, true).await;
            // A tray app can run for weeks; look again once a day.
            tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

/// Asks GitHub whether a newer version exists. Returns that version, or
/// `None` when this one is the latest. Downloads nothing.
pub async fn check(app: &AppHandle, announce: bool) -> Result<Option<String>, String> {
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    let version = update.as_ref().map(|u| u.version.clone());
    let mut previous = None;
    if let Ok(mut slot) = app.state::<Pending>().0.lock() {
        previous = apply_check(&mut slot, update);
    }
    let Some(version) = version else {
        return Ok(None);
    };
    let already_known = previous.as_ref().map(|u| u.version.as_str()) == Some(version.as_str());
    if announce && !already_known {
        crate::receipt::show(
            app,
            crate::receipt::Receipt {
                tone: crate::receipt::Tone::Success,
                title: crate::i18n::tr("update.title", &[("version", &version)]),
                body: crate::i18n::tr("update.body", &[]),
            },
        );
    }
    Ok(Some(version))
}

/// The user said yes: download the new installer, check its signature and
/// run it. The installer closes the app, updates it and starts it again.
/// A failed download keeps the update waiting, so "Try again" really does.
pub async fn download_and_install(app: &AppHandle) -> Result<(), String> {
    let Some(_guard) = InstallGuard::acquire(&INSTALLING) else {
        return Err("An update is already being installed.".into());
    };
    let update = app
        .state::<Pending>()
        .0
        .lock()
        .ok()
        .and_then(|s| s.as_ref().cloned());
    let Some(update) = update else {
        return Err("No update is waiting. Check for updates again.".into());
    };
    // Only the download is bounded: once the app starts closing for the
    // installer, that must run to its end (or resume the app).
    let bytes = within(DOWNLOAD_LIMIT, update.download(|_, _| {}, || {}))
        .await?
        .map_err(|e| e.to_string())?;
    // The installer closes the app: end the work under way first.
    let closing = app.clone();
    let stopped = tauri::async_runtime::spawn_blocking(move || {
        let go_on = crate::tray::may_stop_conversions(&closing);
        if go_on {
            crate::tray::stop_work(&closing);
        }
        go_on
    })
    .await
    .map_err(|e| e.to_string())?;
    if !stopped {
        return Err("The update waits until your conversions are done.".into());
    }
    let rc = crate::rename_convert::state(app);
    let wf = crate::watch_folders::state(app);
    update.install(bytes).map_err(|e| {
        // Still running: go on converting.
        rc.resume();
        wf.resume(Some(app));
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_update_replaces_and_none_clears() {
        let mut slot = None;
        assert_eq!(apply_check(&mut slot, Some("0.1.3")), None);
        assert_eq!(slot, Some("0.1.3"));
        assert_eq!(apply_check(&mut slot, Some("0.1.4")), Some("0.1.3"));
        assert_eq!(slot, Some("0.1.4"));
        assert_eq!(apply_check(&mut slot, None), Some("0.1.4"));
        assert_eq!(slot, None);
    }

    /// A download that never finishes ends at the limit, and the guard goes
    /// with it: the next "Download and restart" is not refused forever.
    #[tokio::test]
    async fn a_stalled_download_times_out_and_releases_the_guard() {
        let flag = AtomicBool::new(false);
        let attempt = || async {
            let Some(_guard) = InstallGuard::acquire(&flag) else {
                return Err("busy".to_string());
            };
            within(
                Duration::from_millis(20),
                std::future::pending::<Result<(), String>>(),
            )
            .await?
        };
        let first = attempt().await.unwrap_err();
        assert!(first.contains("did not finish"), "{first}");
        assert!(!flag.load(Ordering::SeqCst), "the guard was released");
        assert!(attempt().await.unwrap_err().contains("did not finish"));
        // A download that finishes in time is passed through.
        assert_eq!(
            within(Duration::from_secs(5), async { Ok::<_, String>(7) }).await,
            Ok(Ok(7))
        );
    }

    #[test]
    fn only_one_install_runs_and_the_guard_releases() {
        let flag = AtomicBool::new(false);
        let first = InstallGuard::acquire(&flag);
        assert!(first.is_some());
        assert!(InstallGuard::acquire(&flag).is_none());
        // A refused request must not release the first holder's lock.
        assert!(InstallGuard::acquire(&flag).is_none());
        drop(first);
        assert!(InstallGuard::acquire(&flag).is_some());
    }
}
