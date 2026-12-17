//! The conversion wheel's two global shortcuts and its window. No mouse hook
//! and no clipboard monitoring. Keys pressed away from Explorer and the
//! desktop are handed on to the program in front.
use crate::{receipt, rename_convert::debug, settings, wheel_clipboard, wheel_selection};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, PhysicalPosition, PhysicalSize};
use windows_sys::Win32::{
    System::{SystemInformation::GetTickCount64, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0,
            INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
            MOD_SHIFT, VK_CONTROL, VK_F1, VK_F4, VK_MENU, VK_SHIFT,
        },
        WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, TranslateMessage, MSG,
            PM_NOREMOVE, WM_APP, WM_HOTKEY,
        },
    },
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

/// One global key combination, as `RegisterHotKey` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    modifiers: u32,
    key: u16,
}

/// Reads "Ctrl+Alt+Shift+Q". Ctrl or Alt is required, except for function
/// keys: a bare letter would stop the user from typing it anywhere.
pub(crate) fn parse(text: &str) -> Option<Shortcut> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let name = parts.pop()?;
    let mut modifiers = 0;
    for part in parts {
        let flag = match part {
            "Ctrl" => MOD_CONTROL,
            "Alt" => MOD_ALT,
            "Shift" => MOD_SHIFT,
            _ => return None,
        };
        if modifiers & flag != 0 {
            return None;
        }
        modifiers |= flag;
    }
    let function = name
        .strip_prefix('F')
        .and_then(|n| n.parse::<u16>().ok())
        .filter(|n| (1..=12).contains(n));
    let key = match (name.as_bytes(), function) {
        (_, Some(n)) => VK_F1 + n - 1,
        ([c], None) if c.is_ascii_uppercase() || c.is_ascii_digit() => u16::from(*c),
        _ => return None,
    };
    // Alt+F4 closes windows.
    let reserved = key == VK_F4 && modifiers & MOD_ALT != 0;
    let typing = function.is_none() && modifiers & (MOD_CONTROL | MOD_ALT) == 0;
    (!reserved && !typing).then_some(Shortcut { modifiers, key })
}

/// What the settings ask for: files first, then the clipboard.
type Wanted = [Option<Shortcut>; 2];

const RELOAD: u32 = WM_APP + 0x5A;
const REPLY_WAIT: Duration = Duration::from_secs(2);
static THREAD: AtomicU32 = AtomicU32::new(0);
static WANTED: Mutex<Wanted> = Mutex::new([None; 2]);
static SUSPENDED: Mutex<bool> = Mutex::new(false);
static REPLIES: Mutex<Vec<mpsc::Sender<[bool; 2]>>> = Mutex::new(Vec::new());
/// A wheel page that is already loaded and hidden, for the next key press.
static SPARE: Mutex<Option<String>> = Mutex::new(None);
const PAGE: &str = "index.html#/wheel";

fn build(app: &AppHandle, label: &str) -> tauri::Result<tauri::WebviewWindow> {
    tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::App(PAGE.into()))
        .title("ZeroConverter")
        .inner_size(680.0, 680.0)
        .visible(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .build()
}

/// Loads the next wheel in the background, after `wait`, while a shortcut is on.
/// No lock is held while the window is made: making it needs the main thread,
/// which may itself be waiting on `closed`.
pub(crate) fn prepare(app: &AppHandle, wait: Duration) {
    static BUILDING: AtomicBool = AtomicBool::new(false);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        let on = || locked(&WANTED).iter().any(Option::is_some);
        if !on() || locked(&SPARE).is_some() || BUILDING.swap(true, Ordering::AcqRel) {
            return;
        }
        let label = format!("wheel-{}", uuid::Uuid::new_v4());
        if let Ok(window) = build(&app, &label) {
            let mut spare = locked(&SPARE);
            if spare.is_none() && on() {
                *spare = Some(label);
            } else {
                drop(spare);
                let _ = window.destroy();
            }
        }
        BUILDING.store(false, Ordering::Release);
    });
}

/// Frees the waiting window while both shortcuts are off.
fn release_spare(app: &AppHandle) {
    if let Some(label) = locked(&SPARE).take() {
        if let Some(window) = tauri::Manager::get_webview_window(app, &label) {
            let _ = window.destroy();
        }
    }
}

/// A window is gone. After a used wheel, get the next one ready.
pub(crate) fn closed(app: &AppHandle, label: &str) {
    if !label.starts_with("wheel-") {
        return;
    }
    discard(label);
    let was_spare = {
        let mut spare = locked(&SPARE);
        let was = spare.as_deref() == Some(label);
        if was {
            *spare = None;
        }
        was
    };
    if !was_spare {
        prepare(app, Duration::from_millis(400));
    }
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn wanted(s: &settings::Settings) -> Wanted {
    if s.wheel {
        [parse(&s.wheel_files), parse(&s.wheel_clipboard)]
    } else {
        [None; 2]
    }
}

/// Starts the one thread that owns both registrations and their messages.
pub(crate) fn start(app: &AppHandle, settings: &settings::Settings) {
    *locked(&WANTED) = wanted(settings);
    let handle = app.clone();
    let started = std::thread::Builder::new()
        .name("zc-wheel".into())
        .spawn(move || listen(&handle));
    if started.is_err() {
        warning(app, "wheel.conflict");
    }
    // Leave the first seconds after start to the main window.
    prepare(app, Duration::from_secs(3));
}

/// Registers what the settings now say and tells which keys are held.
/// Waits for the wheel thread: never call it on the main thread.
pub(crate) fn apply(app: &AppHandle, settings: &settings::Settings) -> [bool; 2] {
    // Saving ends a recording, whichever of the two calls arrives first.
    *locked(&SUSPENDED) = false;
    *locked(&WANTED) = wanted(settings);
    if settings.wheel {
        prepare(app, Duration::ZERO);
    } else {
        release_spare(app);
    }
    reload()
}

/// Lets go of both keys while the settings page records new ones.
pub(crate) fn suspend(suspended: bool) {
    *locked(&SUSPENDED) = suspended;
    reload();
}

/// Asks the wheel thread to register again and waits for what it now holds.
pub(crate) fn reload() -> [bool; 2] {
    let thread = THREAD.load(Ordering::Acquire);
    if thread == 0 {
        return [false; 2];
    }
    let (reply, held) = mpsc::channel();
    locked(&REPLIES).push(reply);
    // SAFETY: a posted thread message carries no pointers.
    unsafe { PostThreadMessageW(thread, RELOAD, 0, 0) };
    held.recv_timeout(REPLY_WAIT).unwrap_or([false; 2])
}

/// Flips the tray's switch and keeps the choice.
pub(crate) fn toggle(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = settings::save(&app, |s| s.wheel = !s.wheel) {
            eprintln!("{e}");
        }
        let now = settings::load(&app);
        let held = apply(&app, &now);
        if now.wheel && !held[0] {
            warning(&app, "wheel.conflict");
        }
        crate::tray::refresh(&app);
    });
}

/// Registrations of the calling thread. Dropping them frees the keys.
struct Keys([Option<Shortcut>; 2]);

impl Keys {
    /// Each key stands alone: one taken by another program leaves the other.
    fn register(wanted: Wanted) -> Self {
        let mut held = [None; 2];
        for (i, slot) in wanted.into_iter().enumerate() {
            held[i] = slot.filter(|s| hold(i, *s));
        }
        Self(held)
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        for (i, slot) in self.0.iter().enumerate() {
            if slot.is_some() {
                free(i);
            }
        }
    }
}

fn hold(index: usize, s: Shortcut) -> bool {
    // SAFETY: a null window binds the key to this thread's message queue.
    unsafe {
        RegisterHotKey(
            std::ptr::null_mut(),
            index as i32 + 1,
            s.modifiers | MOD_NOREPEAT,
            u32::from(s.key),
        ) != 0
    }
}

fn free(index: usize) {
    // SAFETY: registered by this thread with the same id.
    unsafe { UnregisterHotKey(std::ptr::null_mut(), index as i32 + 1) };
}

fn current() -> Keys {
    let off = *locked(&SUSPENDED);
    Keys::register(if off { [None; 2] } else { *locked(&WANTED) })
}

fn listen(app: &AppHandle) {
    // Kept for the thread's life: selection captures reuse its COM services.
    let _apartment = wheel_selection::Apartment::init();
    // SAFETY: MSG is plain data. PeekMessage creates this thread's queue
    // before its id is published.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
    THREAD.store(
        // SAFETY: no arguments, no failure.
        unsafe { GetCurrentThreadId() },
        Ordering::Release,
    );
    let mut keys = current();
    let mut passed_on: Option<Instant> = None;
    // SAFETY: the loop owns the queue. Other messages belong to the COM
    // apartment that a selection capture opens on this thread.
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        match msg.message {
            RELOAD => {
                drop(keys);
                keys = current();
                let held = keys.0.map(|k| k.is_some());
                for reply in locked(&REPLIES).drain(..) {
                    let _ = reply.send(held);
                }
            }
            WM_HOTKEY => {
                // A press that waited behind a slow capture is stale.
                let age = (unsafe { GetTickCount64() } as u32).wrapping_sub(msg.time);
                // A key that was just handed on must not come back here.
                let echo = passed_on.is_some_and(|at| at.elapsed() < Duration::from_millis(150));
                let index = usize::from(msg.wParam == 2);
                debug(&format!("wheel: key {index} age={age} echo={echo}"));
                if age > 250 || echo {
                    continue;
                }
                match open(app, index == 1) {
                    Ok(()) => {}
                    Err(Refused::Elsewhere) => {
                        if let Some(shortcut) = keys.0[index] {
                            pass_on(index, shortcut);
                            passed_on = Some(Instant::now());
                        }
                    }
                    Err(Refused::Because(code)) => warning(app, code),
                }
            }
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
}

/// The program in front gets the keys it would have had without the wheel.
fn pass_on(index: usize, s: Shortcut) {
    let held = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    let still_down = [
        (MOD_CONTROL, VK_CONTROL),
        (MOD_ALT, VK_MENU),
        (MOD_SHIFT, VK_SHIFT),
    ]
    .into_iter()
    .all(|(flag, key)| (s.modifiers & flag != 0) == held(key));
    debug(&format!("wheel: key {index} handed on={still_down}"));
    // Without its modifiers the key alone would type a letter.
    if !still_down {
        return;
    }
    let event = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: s.key,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let events = [event(0), event(KEYEVENTF_KEYUP)];
    free(index);
    // SAFETY: the array outlives the call and the size is that of INPUT.
    unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    // The input is delivered asynchronously. Registering at once would only
    // catch it again.
    std::thread::sleep(Duration::from_millis(40));
    hold(index, s);
}

/// Why no wheel opened.
enum Refused {
    /// The pointer is not over Explorer or the desktop.
    Elsewhere,
    Because(&'static str),
}

impl From<&'static str> for Refused {
    fn from(code: &'static str) -> Self {
        Self::Because(code)
    }
}

fn open(app: &AppHandle, clipboard: bool) -> Result<(), Refused> {
    const ERROR: &str = "wheel.unavailable";
    if CURRENT.lock().map_err(|_| ERROR)?.is_some() {
        return Ok(());
    }
    let started = Instant::now();
    let cursor = app.cursor_position().map_err(|_| ERROR)?;
    let (x, y) = (cursor.x.round() as i32, cursor.y.round() as i32);
    let over_shell = wheel_selection::over_shell(x, y);
    let snapshot = if clipboard {
        Some(wheel_clipboard::capture().map_err(|reason| {
            debug(&format!("wheel: no clipboard image: {reason}"));
            if over_shell {
                Refused::Because("wheel.noImage")
            } else {
                Refused::Elsewhere
            }
        })?)
    } else if over_shell {
        None
    } else {
        return Err(Refused::Elsewhere);
    };
    let paths = match &snapshot {
        Some(s) => vec![s.path().to_owned()],
        None => wheel_selection::capture(x, y).map_err(|reason| {
            debug(&format!("wheel: no file at {x},{y}: {reason}"));
            "wheel.noSelection"
        })?,
    };
    if paths.is_empty() || paths.iter().any(|p| p.to_str().is_none()) {
        return Err(ERROR.into());
    }
    debug(&format!("wheel: source after {:?}", started.elapsed()));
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
    // The waiting window if there is one, otherwise a new one that loads now.
    let spare = locked(&SPARE)
        .take()
        .and_then(|label| tauri::Manager::get_webview_window(app, &label).map(|w| (label, w)));
    let (label, window) = match spare {
        Some(ready) => ready,
        None => {
            let label = format!("wheel-{}", uuid::Uuid::new_v4());
            let window = build(app, &label).map_err(|_| ERROR)?;
            (label, window)
        }
    };
    *CURRENT.lock().map_err(|_| ERROR)? = Some(Session {
        label: label.clone(),
        anchor: [
            (cursor.x - position.x as f64) / scale,
            (cursor.y - position.y as f64) / scale,
        ],
        paths,
        snapshot,
    });
    let result = window
        .set_position(position)
        .and_then(|_| window.set_size(PhysicalSize::new(w, h)))
        .and_then(|_| tauri::Emitter::emit_to(&window, label.as_str(), "wheel://open", ()))
        .and_then(|_| window.show())
        .and_then(|_| window.set_focus());
    if result.is_err() {
        let _ = window.destroy();
    }
    if result.is_err() {
        discard(&label);
        return Err(ERROR.into());
    }
    debug(&format!("wheel: shown after {:?}", started.elapsed()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_need_a_modifier_unless_they_are_function_keys() {
        let alt_q = Shortcut {
            modifiers: MOD_ALT,
            key: u16::from(b'Q'),
        };
        assert_eq!(parse("Alt+Q"), Some(alt_q));
        assert_eq!(
            parse("Ctrl+Shift+7"),
            Some(Shortcut {
                modifiers: MOD_CONTROL | MOD_SHIFT,
                key: u16::from(b'7'),
            })
        );
        assert_eq!(
            parse("F9"),
            Some(Shortcut {
                modifiers: 0,
                key: VK_F1 + 8,
            })
        );
        for bad in [
            "",
            "Q",
            "Shift+Q",
            "Alt",
            "Alt+",
            "Alt+Alt+Q",
            "Alt+q",
            "Alt+Ö",
            "Win+Q",
            "Alt+F4",
            "F0",
            "F13",
            "Alt+QQ",
            "+",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_default_shortcuts_are_usable_and_off_means_neither() {
        let mut s = settings::Settings::default();
        assert!(wanted(&s).iter().all(Option::is_some));
        s.wheel_files = "nonsense".into();
        assert_eq!(wanted(&s)[0], None);
        assert!(wanted(&s)[1].is_some(), "one bad key leaves the other");
        s.wheel = false;
        assert_eq!(wanted(&s), [None; 2]);
    }
}
