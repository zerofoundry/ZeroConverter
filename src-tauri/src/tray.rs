// ==============================================================================
// OWNERSHIP:
//   System tray: ZeroConverter keeps listening for renames after the window
//   closes. Menu: open, rename-to-convert on/off, start with Windows, quit.
// ==============================================================================
use std::sync::atomic::Ordering;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_autostart::ManagerExt;

/// Whether closing may go on: yes when the queue is idle, otherwise the
/// user's answer. Waits for that answer: never call it on the main thread.
pub fn may_stop_conversions(app: &AppHandle) -> bool {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    static ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if app.state::<crate::AppState>().jobs.unfinished() == 0 {
        return true;
    }
    // A second Quit while the question is open adds no second question.
    if ASKING.swap(true, Ordering::AcqRel) {
        return false;
    }
    let yes = app
        .dialog()
        .message(crate::i18n::tr("closing.body", &[]))
        .title("ZeroConverter")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            crate::i18n::tr("closing.stop", &[]),
            crate::i18n::tr("closing.keep", &[]),
        ))
        .blocking_show();
    ASKING.store(false, Ordering::Release);
    yes
}

/// Ends all work before the app closes: a file swap under way finishes, and
/// queue and wheel jobs are cancelled, so no FFmpeg process or scratch folder
/// is left behind.
pub fn stop_work(app: &AppHandle) {
    crate::watch_folders::state(app).shut_down(SHUTDOWN_WAIT);
    crate::rename_convert::state(app).shut_down(SHUTDOWN_WAIT);
    app.state::<crate::AppState>()
        .jobs
        .cancel_all(SHUTDOWN_WAIT);
}

const TRAY_ID: &str = "zc-tray";

/// How long Quit and an update wait for a file swap under way.
pub const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg_attr(test, allow(dead_code))]
fn build_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let enabled = crate::rename_convert::state(app)
        .enabled
        .load(Ordering::Relaxed);
    let wf = crate::watch_folders::state(app);
    let wf_enabled = wf.enabled.load(Ordering::Relaxed);
    let has_watch_folders = wf.has_rules();
    let autostart = app.autolaunch().is_enabled().unwrap_or(false);
    let open = MenuItem::with_id(
        app,
        "open",
        crate::i18n::tr("tray.open", &[]),
        true,
        None::<&str>,
    )?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    #[cfg(windows)]
    let wheel = {
        let saved = crate::settings::load(app);
        CheckMenuItem::with_id(
            app,
            "wheel",
            if saved.wheel_files.is_empty() {
                crate::i18n::tr("wheel.title", &[])
            } else {
                format!(
                    "{} ({})",
                    crate::i18n::tr("wheel.title", &[]),
                    saved.wheel_files
                )
            },
            true,
            saved.wheel,
            None::<&str>,
        )?
    };
    let rename = CheckMenuItem::with_id(
        app,
        "rename",
        crate::i18n::tr("tray.rename", &[]),
        true,
        enabled,
        None::<&str>,
    )?;
    let auto_convert = CheckMenuItem::with_id(
        app,
        "autoconvert",
        crate::i18n::tr("tray.autoConvert", &[]),
        true,
        wf_enabled,
        None::<&str>,
    )?;
    let auto_item = CheckMenuItem::with_id(
        app,
        "autostart",
        crate::i18n::tr("tray.autostart", &[]),
        true,
        autostart,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        crate::i18n::tr("tray.quit", &[]),
        true,
        None::<&str>,
    )?;
    if has_watch_folders {
        Menu::with_items(
            app,
            &[
                &open,
                &sep1,
                &rename,
                #[cfg(windows)]
                &wheel,
                &auto_convert,
                &auto_item,
                &sep2,
                &quit,
            ],
        )
    } else {
        Menu::with_items(
            app,
            &[
                &open,
                &sep1,
                &rename,
                #[cfg(windows)]
                &wheel,
                &auto_item,
                &sep2,
                &quit,
            ],
        )
    }
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app)?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("ZeroConverter · rename a file to convert it")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            #[cfg(windows)]
            "wheel" => crate::wheel::toggle(app),
            "rename" => {
                let rc = crate::rename_convert::state(app);
                let next = !rc.enabled.load(Ordering::Relaxed);
                rc.enabled.store(next, Ordering::Relaxed);
                if let Err(e) = crate::settings::save(app, |s| s.rename_convert = next) {
                    eprintln!("{e}");
                }
                refresh(app);
            }
            "autoconvert" => {
                // Saving, re-badging folders and starting watches can wait on
                // a slow or offline drive: never on the main (UI) thread.
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Err(e) = crate::watch_folders::state(&app).toggle_enabled(&app) {
                        eprintln!("{e}");
                    }
                });
            }
            "autostart" => {
                let launcher = app.autolaunch();
                let _ = if launcher.is_enabled().unwrap_or(false) {
                    launcher.disable()
                } else {
                    launcher.enable()
                };
                refresh(app);
            }
            "quit" => {
                let app = app.clone();
                std::thread::spawn(move || {
                    if may_stop_conversions(&app) {
                        stop_work(&app);
                        app.exit(0);
                    }
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// Rebuilds the menu so check marks follow the real state.
pub fn refresh(app: &AppHandle) {
    #[cfg(not(test))]
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), build_menu(app)) {
        let _ = tray.set_menu(Some(menu));
    }
    #[cfg(test)]
    let _ = app;
}

/// The settings page the window should open next, kept until the window asks
/// (`take_settings_request`): an event alone is lost if the page is still
/// loading.
static SETTINGS_REQUEST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static ACTIVITY_REQUEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Brings the window forward with Settings open at `section`.
pub fn open_settings(app: &AppHandle, section: &str) {
    use tauri::Emitter;
    *SETTINGS_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(section.to_string());
    show_main(app);
    let _ = app.emit_to("main", "settings://open", section);
}

pub fn take_settings_request() -> Option<String> {
    SETTINGS_REQUEST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Brings the window forward with the Activity Log dialog open.
pub fn open_activity(app: &AppHandle) {
    use tauri::Emitter;
    ACTIVITY_REQUEST.store(true, Ordering::SeqCst);
    show_main(app);
    let _ = app.emit_to("main", "activity://open", ());
}

pub fn take_activity_request() -> bool {
    ACTIVITY_REQUEST.swap(false, Ordering::SeqCst)
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
