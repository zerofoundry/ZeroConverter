//! Windows wheel preview. No hooks or clipboard monitoring. Both shortcuts
//! are opt-in until the Explorer tab tests are complete.
use crate::{receipt, wheel_clipboard, wheel_selection};
use std::{path::PathBuf, sync::Mutex};
use tauri::{AppHandle, PhysicalPosition, PhysicalSize};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT},
    WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY},
};

pub(crate) struct Session {
    pub label: String,
    pub anchor: [f64; 2],
    pub paths: Vec<PathBuf>,
    pub snapshot: Option<wheel_clipboard::Snapshot>,
}
pub(crate) static CURRENT: Mutex<Option<Session>> = Mutex::new(None);

pub(crate) fn discard(label: &str) {
    if let Ok(mut state) = CURRENT.lock() {
        if state.as_ref().is_some_and(|s| s.label == label) {
            *state = None;
        }
    }
}

fn warning(app: &AppHandle, key: &str) {
    receipt::show(
        app,
        receipt::Receipt {
            tone: receipt::Tone::Warning,
            title: "ZeroConverter".into(),
            body: crate::i18n::tr(key, &[]),
        },
    );
}

fn key(s: &str) -> Option<u32> {
    match s.as_bytes() {
        [k] if k.is_ascii_alphabetic() => Some(k.to_ascii_uppercase() as u32),
        _ => None,
    }
}

use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::{
    System::{SystemInformation::GetTickCount64, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::UnregisterHotKey,
        WindowsAndMessaging::{PostThreadMessageW, WM_QUIT},
    },
};

// Session-only preview. Registration belongs to the message-loop thread.
const STARTING: u32 = u32::MAX;
static THREAD: AtomicU32 = AtomicU32::new(0);

pub(crate) fn enabled() -> bool {
    THREAD.load(Ordering::Acquire) != 0
}

pub(crate) fn shortcuts() -> [String; 2] {
    [("ZC_WHEEL_KEY", "Q"), ("ZC_CLIPBOARD_KEY", "J")].map(|(var, default)| {
        let value = std::env::var(var).unwrap_or_default();
        if key(&value).is_some() {
            value.to_ascii_uppercase()
        } else {
            default.to_owned()
        }
    })
}

pub(crate) fn toggle(app: &AppHandle) {
    match THREAD.compare_exchange(0, STARTING, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            let handle = app.clone();
            if std::thread::Builder::new()
                .name("zc-wheel".into())
                .spawn(move || {
                    if !listen(&handle) {
                        warning(&handle, "wheel.conflict")
                    }
                    THREAD.store(0, Ordering::Release);
                    crate::tray::refresh(&handle);
                })
                .is_err()
            {
                THREAD.store(0, Ordering::Release);
                warning(app, "wheel.conflict");
                crate::tray::refresh(app);
            }
        }
        Err(id) if id != STARTING => {
            // SAFETY: the registered listener owns this message queue.
            unsafe {
                PostThreadMessageW(id, WM_QUIT, 0, 0);
            }
        }
        _ => {}
    }
}

fn listen(handle: &AppHandle) -> bool {
    // SAFETY: null HWND targets this thread, all registrations are removed
    // here, including partial success if the other shortcut was taken.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        for (i, value) in shortcuts().iter().enumerate() {
            if RegisterHotKey(
                std::ptr::null_mut(),
                i as i32 + 1,
                MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                value.as_bytes()[0] as u32,
            ) == 0
            {
                if i == 1 {
                    UnregisterHotKey(std::ptr::null_mut(), 1);
                }
                return false;
            }
        }
        // PeekMessage creates the thread queue before publishing its ID.
        windows_sys::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &mut msg,
            std::ptr::null_mut(),
            0,
            0,
            0,
        );
        THREAD.store(GetCurrentThreadId(), Ordering::Release);
        crate::tray::refresh(handle);
        while GetMessageW(&mut msg, std::ptr::null_mut(), WM_HOTKEY, WM_HOTKEY) > 0 {
            if (GetTickCount64() as u32).wrapping_sub(msg.time) > 250 {
                continue;
            }
            if let Err(code) = open(handle, msg.wParam == 2) {
                warning(handle, code)
            }
        }
        for id in 1..=2 {
            UnregisterHotKey(std::ptr::null_mut(), id);
        }
    }
    true
}

fn open(app: &AppHandle, clipboard: bool) -> Result<(), &'static str> {
    const ERROR: &str = "wheel.unavailable";
    if CURRENT.lock().map_err(|_| ERROR)?.is_some() {
        return Ok(());
    }
    let cursor = app.cursor_position().map_err(|_| ERROR)?;
    let snapshot = if clipboard {
        Some(wheel_clipboard::capture().map_err(|_| "wheel.noImage")?)
    } else {
        None
    };
    let paths = match &snapshot {
        Some(s) => vec![s.path().to_owned()],
        None => wheel_selection::capture(cursor.x.round() as i32, cursor.y.round() as i32)
            .map_err(|_| "wheel.noSelection")?,
    };
    if paths.is_empty() || paths.iter().any(|p| p.to_str().is_none()) {
        return Err(ERROR);
    }
    let monitor = app
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .ok_or(ERROR)?;
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let side = (680.0 * scale).round() as u32;
    let w = side.min(area.size.width);
    let h = side.min(area.size.height);
    let place = |pos: f64, min: i32, range: u32, size: u32| {
        (pos.round() as i32 - size as i32 / 2).clamp(min, min + (range - size) as i32)
    };
    let position = PhysicalPosition::new(
        place(cursor.x, area.position.x, area.size.width, w),
        place(cursor.y, area.position.y, area.size.height, h),
    );
    let label = format!("wheel-{}", uuid::Uuid::new_v4());
    *CURRENT.lock().map_err(|_| ERROR)? = Some(Session {
        label: label.clone(),
        anchor: [
            (cursor.x - position.x as f64) / scale,
            (cursor.y - position.y as f64) / scale,
        ],
        paths,
        snapshot,
    });
    let result = (|| -> tauri::Result<()> {
        let window = tauri::WebviewWindowBuilder::new(
            app,
            &label,
            tauri::WebviewUrl::App("index.html#/wheel".into()),
        )
        .title("ZeroConverter")
        .visible(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .build()?;
        if let Err(e) = window
            .set_position(position)
            .and_then(|_| window.set_size(PhysicalSize::new(w, h)))
            .and_then(|_| window.show())
            .and_then(|_| window.set_focus())
        {
            let _ = window.destroy();
            return Err(e);
        }
        Ok(())
    })();
    if result.is_err() {
        discard(&label);
        return Err(ERROR);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn hotkey_is_one_ascii_letter() {
        assert_eq!(super::key("q"), Some(81));
        for bad in ["", "1", "Alt", "ö", " "] {
            assert_eq!(super::key(bad), None)
        }
    }
}
