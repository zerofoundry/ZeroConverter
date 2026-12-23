//! The mouse and drag ways of opening the wheel. Two low-level hooks run on a
//! thread of their own. They only look at window classes and post to the wheel
//! thread, so the mouse and keyboard never wait for a capture. Windows drops a
//! hook that answers too slowly, so nothing slow may ever run here.
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_CONTROL,
            VK_F1, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SPACE,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetAncestor, GetClassNameW, GetCursorPos, GetMessageW,
            GetSystemMetrics, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
            UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, HC_ACTION, KBDLLHOOKSTRUCT,
            LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXDRAG, SM_CYDRAG,
            SM_SWAPBUTTON, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_QUIT, WM_SYSKEYDOWN,
            WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
        },
    },
};

/// Posted to the wheel thread. The point travels packed in `lParam`.
pub(crate) const BUTTON_DOWN: u32 = WM_APP + 0x60;
pub(crate) const BUTTON_UP: u32 = WM_APP + 0x61;
pub(crate) const DRAG_KEY_DOWN: u32 = WM_APP + 0x62;
pub(crate) const DRAG_END: u32 = WM_APP + 0x63;

/// The wheel button: 0 none, 1 middle, 2 back (X1), 3 forward (X2).
static BUTTON: AtomicU32 = AtomicU32::new(0);
/// The virtual key that opens the wheel during a drag, 0 for none.
static DRAG_KEY: AtomicU32 = AtomicU32::new(0);
static TARGET: AtomicU32 = AtomicU32::new(0);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);

// Touched only by the hooks, which all run on the hook thread.
static BUTTON_HELD: AtomicBool = AtomicBool::new(false);
static LEFT_DOWN: AtomicBool = AtomicBool::new(false);
static DOWN_X: AtomicI32 = AtomicI32::new(0);
static DOWN_Y: AtomicI32 = AtomicI32::new(0);
static DRAG_OPEN: AtomicBool = AtomicBool::new(false);
static KEY_HELD: AtomicBool = AtomicBool::new(false);

/// "middle", "x1", "x2", or "" for none.
pub(crate) fn parse_button(name: &str) -> Option<u32> {
    match name {
        "" => Some(0),
        "middle" => Some(1),
        "x1" => Some(2),
        "x2" => Some(3),
        _ => None,
    }
}

/// "Space", one letter or digit, "F1" to "F12", or "" for none. Shift, Ctrl
/// and Alt are out: during a drag they choose move, copy or shortcut. Esc
/// cancels the drag itself.
pub(crate) fn parse_drag_key(name: &str) -> Option<u32> {
    let function = name
        .strip_prefix('F')
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=12).contains(n));
    match (name, name.as_bytes(), function) {
        ("", _, _) => Some(0),
        ("Space", _, _) => Some(u32::from(VK_SPACE)),
        (_, _, Some(n)) => Some(u32::from(VK_F1) + n - 1),
        (_, [c], None) if c.is_ascii_uppercase() || c.is_ascii_digit() => Some(u32::from(*c)),
        _ => None,
    }
}

/// Installs or removes the hooks for these choices. `target` is the wheel
/// thread. Call it from that thread.
pub(crate) fn configure(target: u32, button: u32, drag_key: u32) {
    TARGET.store(target, Ordering::Release);
    BUTTON.store(button, Ordering::Release);
    DRAG_KEY.store(drag_key, Ordering::Release);
    let old = HOOK_THREAD.swap(0, Ordering::AcqRel);
    if old != 0 {
        // SAFETY: a posted thread message carries no pointers.
        unsafe { PostThreadMessageW(old, WM_QUIT, 0, 0) };
    }
    // Nothing held carries over to the new hooks.
    for flag in [&BUTTON_HELD, &LEFT_DOWN, &DRAG_OPEN, &KEY_HELD] {
        flag.store(false, Ordering::Relaxed);
    }
    if button != 0 || drag_key != 0 {
        // Wait until the new thread is known, so that the next call stops it
        // too and never leaves a second set of hooks running.
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("zc-wheel-input".into())
            .spawn(move || run(drag_key != 0, ready))
            .is_ok()
        {
            let _ = started.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

fn run(keyboard: bool, ready: std::sync::mpsc::SyncSender<()>) {
    // SAFETY: hooks are set and removed on this thread, which pumps messages
    // until it is told to quit. No pointer outlives the call that gets it.
    unsafe {
        // Every mouse move in Windows waits for this thread, also while a
        // batch keeps every core busy.
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
        let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), std::ptr::null_mut(), 0);
        let keys = if keyboard {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), std::ptr::null_mut(), 0)
        } else {
            std::ptr::null_mut()
        };
        crate::rename_convert::debug(&format!(
            "wheel: hooks mouse={} keyboard={}",
            !mouse.is_null(),
            !keys.is_null()
        ));
        HOOK_THREAD.store(GetCurrentThreadId(), Ordering::Release);
        let _ = ready.send(());
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
        if !mouse.is_null() {
            UnhookWindowsHookEx(mouse);
        }
        if !keys.is_null() {
            UnhookWindowsHookEx(keys);
        }
    }
}

pub(crate) fn pack(x: i32, y: i32) -> LPARAM {
    ((i64::from(x as u32) << 32) | i64::from(y as u32)) as LPARAM
}

pub(crate) fn unpack(l: LPARAM) -> (i32, i32) {
    let v = l as i64;
    ((v >> 32) as u32 as i32, v as u32 as i32)
}

fn post(message: u32, x: i32, y: i32) {
    // SAFETY: a posted thread message carries no pointers.
    unsafe { PostThreadMessageW(TARGET.load(Ordering::Acquire), message, 0, pack(x, y)) };
}

/// Whether Explorer or the desktop owns the window at this point. A class
/// lookup only: fast enough for a hook.
fn shell_at(x: i32, y: i32) -> bool {
    // SAFETY: plain queries. The buffer is ours and its length is passed.
    unsafe {
        let top: HWND = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        let mut name = [0u16; 32];
        let len = GetClassNameW(top, name.as_mut_ptr(), name.len() as i32) as usize;
        matches!(
            String::from_utf16_lossy(&name[..len]).as_str(),
            "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW"
        )
    }
}

/// Some(true) for a press and Some(false) for a release of the wheel button.
fn wheel_button(message: u32, data: u32) -> Option<bool> {
    let button = BUTTON.load(Ordering::Acquire);
    let x_button = data >> 16;
    match (message, button) {
        (WM_MBUTTONDOWN, 1) => Some(true),
        (WM_MBUTTONUP, 1) => Some(false),
        (WM_XBUTTONDOWN | WM_XBUTTONUP, 2 | 3) if x_button == button - 1 => {
            Some(message == WM_XBUTTONDOWN)
        }
        _ => None,
    }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        // Our own clicks, handed back to Explorer, must pass untouched.
        if info.flags & LLMHF_INJECTED == 0 {
            let (x, y) = (info.pt.x, info.pt.y);
            let message = wparam as u32;
            match message {
                WM_LBUTTONDOWN => {
                    DRAG_OPEN.store(false, Ordering::Relaxed);
                    LEFT_DOWN.store(shell_at(x, y), Ordering::Relaxed);
                    DOWN_X.store(x, Ordering::Relaxed);
                    DOWN_Y.store(y, Ordering::Relaxed);
                }
                WM_LBUTTONUP => {
                    LEFT_DOWN.store(false, Ordering::Relaxed);
                    if DRAG_OPEN.swap(false, Ordering::Relaxed) {
                        post(DRAG_END, x, y);
                    }
                }
                _ => match wheel_button(message, info.mouseData) {
                    Some(true) if shell_at(x, y) => {
                        BUTTON_HELD.store(true, Ordering::Relaxed);
                        post(BUTTON_DOWN, x, y);
                        return 1;
                    }
                    Some(false) if BUTTON_HELD.swap(false, Ordering::Relaxed) => {
                        post(BUTTON_UP, x, y);
                        return 1;
                    }
                    _ => {}
                },
            }
        }
    }
    // SAFETY: passes the event on, as every hook must.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Whether the (logical) left button is down right now. The hook can miss its
/// release over an elevated window, and a drag state left behind would keep
/// eating the drag key everywhere.
fn left_held() -> bool {
    // SAFETY: plain queries. GetAsyncKeyState reads physical buttons.
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(i32::from(button)) < 0
    }
}

/// Ctrl, Alt or Windows is down: Alt+Space, Win+Space and Ctrl+Space are
/// Windows' own, even during a drag.
fn modifier_held() -> bool {
    // SAFETY: plain queries.
    [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key)) } < 0)
}

/// The pointer has moved far enough from the press for Windows to call it a drag.
fn dragging() -> bool {
    let mut now = POINT { x: 0, y: 0 };
    // SAFETY: plain queries.
    unsafe {
        GetCursorPos(&mut now) != 0
            && ((now.x - DOWN_X.load(Ordering::Relaxed)).abs() > GetSystemMetrics(SM_CXDRAG)
                || (now.y - DOWN_Y.load(Ordering::Relaxed)).abs() > GetSystemMetrics(SM_CYDRAG))
    }
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let key = DRAG_KEY.load(Ordering::Acquire);
        if key != 0 && info.vkCode == key && info.flags & LLKHF_INJECTED == 0 {
            let message = wparam as u32;
            if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                if (DRAG_OPEN.load(Ordering::Relaxed) || LEFT_DOWN.load(Ordering::Relaxed))
                    && !left_held()
                {
                    LEFT_DOWN.store(false, Ordering::Relaxed);
                    // A wheel that was opened by this drag waits for its end.
                    if DRAG_OPEN.swap(false, Ordering::Relaxed) {
                        post(DRAG_END, 0, 0);
                    }
                }
                // Repeats while the wheel is already open.
                if DRAG_OPEN.load(Ordering::Relaxed) {
                    return 1;
                }
                // Only during a drag that began in Explorer or on the
                // desktop. Anywhere else the key types as usual.
                if LEFT_DOWN.load(Ordering::Relaxed) && dragging() && !modifier_held() {
                    DRAG_OPEN.store(true, Ordering::Relaxed);
                    KEY_HELD.store(true, Ordering::Relaxed);
                    post(
                        DRAG_KEY_DOWN,
                        DOWN_X.load(Ordering::Relaxed),
                        DOWN_Y.load(Ordering::Relaxed),
                    );
                    return 1;
                }
                // This press types as usual, so its release must too.
                KEY_HELD.store(false, Ordering::Relaxed);
            } else if matches!(message, WM_KEYUP | WM_SYSKEYUP)
                && KEY_HELD.swap(false, Ordering::Relaxed)
            {
                return 1;
            }
        }
    }
    // SAFETY: passes the event on, as every hook must.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// A replayed click lands where the pointer is now. Reading the files can
/// take a while in a slow window, and by then that may be another program: a
/// middle click there closes a browser tab.
fn still_meant(pressed: (i32, i32), now: (i32, i32), age_ms: u32) -> bool {
    let near = |a: i32, b: i32| a.abs_diff(b) <= 16;
    age_ms <= 1000 && near(pressed.0, now.0) && near(pressed.1, now.1)
}

/// Gives a press that was not on a file back to Explorer, as a plain click,
/// or drops it when it would reach something else.
pub(crate) fn hand_back(pressed: (i32, i32), age_ms: u32) {
    let mut now = POINT { x: 0, y: 0 };
    // SAFETY: writes one POINT.
    if unsafe { GetCursorPos(&mut now) } == 0
        || !still_meant(pressed, (now.x, now.y), age_ms)
        || !shell_at(now.x, now.y)
    {
        return;
    }
    let (down, up, data) = match BUTTON.load(Ordering::Acquire) {
        1 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        b @ (2 | 3) => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, b - 1),
        _ => return,
    };
    let event = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let events = [event(down), event(up)];
    // SAFETY: the array outlives the call and the size is that of INPUT.
    // The hook lets injected input through, so this is not caught again.
    unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_read_strictly() {
        assert_eq!(parse_button("middle"), Some(1));
        assert_eq!(parse_button("x2"), Some(3));
        assert_eq!(parse_button(""), Some(0));
        assert_eq!(parse_button("left"), None);
        assert_eq!(parse_drag_key("Space"), Some(u32::from(VK_SPACE)));
        assert_eq!(parse_drag_key("K"), Some(u32::from(b'K')));
        assert_eq!(parse_drag_key("F12"), Some(u32::from(VK_F1) + 11));
        assert_eq!(parse_drag_key(""), Some(0));
        for bad in ["Shift", "Ctrl", "Alt", "Esc", "k", "F13", "KK", "Alt+Q"] {
            assert_eq!(parse_drag_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_click_is_only_handed_back_soon_and_in_place() {
        assert!(still_meant((100, 100), (104, 97), 80));
        assert!(!still_meant((100, 100), (100, 100), 1500));
        assert!(!still_meant((100, 100), (900, 100), 80));
        assert!(!still_meant((-1900, 40), (20, 40), 80), "other monitor");
    }

    #[test]
    fn points_survive_packing_on_every_monitor() {
        for (x, y) in [(0, 0), (-1920, 1080), (5119, -2160), (i32::MIN, i32::MAX)] {
            assert_eq!(unpack(pack(x, y)), (x, y));
        }
    }
}
