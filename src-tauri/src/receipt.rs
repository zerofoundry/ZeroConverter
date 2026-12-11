// ==============================================================================
// OWNERSHIP:
//   Desktop notifications: a compact, dynamically sized card in the
//   bottom-right corner of the screen the user is on, over other apps, with a
//   completion sound and an in-memory Activity Log ring buffer so every
//   conversion notice and error remains readable and copyable in full.
// ==============================================================================
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};

const LABEL: &str = "receipt";
/// Card width and height bounds in logical pixels (ZeroFoundry standard: 390 × 158).
const WIDTH: f64 = 390.0;
const DEFAULT_HEIGHT: f64 = 158.0;
const MIN_HEIGHT: f64 = 158.0;
const MAX_HEIGHT: f64 = 280.0;
const MARGIN: f64 = 16.0;
/// Transparent space around the card inside the window. WebView2 rounds its
/// drawing surface up to whole device-independent pixels, so at fractional
/// scales (125 %, 150 %) it can overhang the window by a pixel on the right
/// and bottom; an edge-to-edge card loses its border there.
const GUTTER: f64 = 2.0;
const SUCCESS_VISIBLE_FOR: Duration = Duration::from_secs(4);
const ISSUE_VISIBLE_FOR: Duration = Duration::from_secs(8);
const HOVER_RELEASE_GRACE: Duration = Duration::from_millis(1600);
/// The page must paint the new card before the window is shown.
const PAINT_DEADLINE: Duration = Duration::from_secs(3);
const QUEUE_LIMIT: usize = 4;
/// Maximum number of recent notifications kept in the in-memory Activity Log.
pub const MAX_ACTIVITY_ENTRIES: usize = 200;

/// The ZeroFoundry notification sounds.
pub const SOUNDS: &[(&str, &[u8])] = &[
    (
        "silver",
        include_bytes!("../assets/notification-silver.wav"),
    ),
    ("satin", include_bytes!("../assets/notification-satin.wav")),
    ("bloom", include_bytes!("../assets/notification-bloom.wav")),
    ("felt", include_bytes!("../assets/notification-felt.wav")),
];

fn sound(id: &str) -> &'static [u8] {
    SOUNDS
        .iter()
        .find(|(name, _)| *name == id)
        .unwrap_or(&SOUNDS[0])
        .1
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Success,
    Warning,
    Failure,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub tone: Tone,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPrefs {
    pub enabled: bool,
    pub sound: bool,
    /// One of `SOUNDS`.
    pub sound_id: String,
    /// 0..=100
    pub volume: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivityEntry {
    pub id: u64,
    pub timestamp_ms: u64,
    pub tone: Tone,
    pub title: String,
    pub body: String,
}

#[derive(Default)]
struct ActivityLog {
    next_id: u64,
    entries: VecDeque<ActivityEntry>,
}

impl ActivityLog {
    fn record(&mut self, receipt: &Receipt, timestamp_ms: u64) -> ActivityEntry {
        self.next_id = self.next_id.saturating_add(1);
        let entry = ActivityEntry {
            id: self.next_id,
            timestamp_ms,
            tone: receipt.tone,
            title: receipt.title.clone(),
            body: receipt.body.clone(),
        };
        self.entries.push_front(entry.clone());
        while self.entries.len() > MAX_ACTIVITY_ENTRIES {
            self.entries.pop_back();
        }
        entry
    }

    fn list(&self) -> Vec<ActivityEntry> {
        self.entries.iter().cloned().collect()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

static ACTIVITY: OnceLock<Mutex<ActivityLog>> = OnceLock::new();

fn activity_log() -> &'static Mutex<ActivityLog> {
    ACTIVITY.get_or_init(|| Mutex::new(ActivityLog::default()))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u128::from(u64::MAX)) as u64)
}

fn visible_duration(tone: Tone) -> Duration {
    match tone {
        Tone::Success => SUCCESS_VISIBLE_FOR,
        Tone::Warning | Tone::Failure => ISSUE_VISIBLE_FOR,
    }
}

fn clamp_height(height: Option<f64>) -> f64 {
    match height {
        Some(h) if h.is_finite() => h.ceil().clamp(MIN_HEIGHT, MAX_HEIGHT),
        _ => DEFAULT_HEIGHT,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardControl {
    Hover(bool),
    Dismiss,
}

struct Shared {
    queue: Sender<Receipt>,
    painted: Sender<Option<f64>>,
    controls: Sender<CardControl>,
    pending: std::sync::atomic::AtomicUsize,
    current: Mutex<Option<Receipt>>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// Creates the hidden window and the worker. Call once from setup.
pub fn init(app: &AppHandle) -> tauri::Result<()> {
    tauri::WebviewWindowBuilder::new(
        app,
        LABEL,
        tauri::WebviewUrl::App("index.html#/receipt".into()),
    )
    .title("ZeroConverter")
    .inner_size(WIDTH + 2.0 * GUTTER, DEFAULT_HEIGHT + 2.0 * GUTTER)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .resizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .focusable(false)
    .visible(false)
    .build()?;

    let (queue, jobs) = mpsc::channel();
    let (painted, paints) = mpsc::channel();
    let (controls_tx, controls_rx) = mpsc::channel();
    let _ = SHARED.set(Shared {
        queue,
        painted,
        controls: controls_tx,
        pending: Default::default(),
        current: Mutex::new(None),
    });
    let app = app.clone();
    std::thread::Builder::new()
        .name("zc-receipt".into())
        .spawn(move || worker(app, jobs, paints, controls_rx))
        .map(|_| ())
        .map_err(tauri::Error::from)
}

/// Records the event in the Activity Log and queues a desktop notification card.
/// Activity entries are always recorded even if desktop popups are disabled or full.
pub fn show(app: &AppHandle, receipt: Receipt) {
    show_inner(app, receipt, true);
}

/// Shows a preview notification card without adding a fake entry to the Activity Log.
pub fn show_preview(app: &AppHandle, receipt: Receipt) {
    show_inner(app, receipt, false);
}

fn show_inner(app: &AppHandle, receipt: Receipt, record_activity: bool) {
    if record_activity {
        let entry = activity_log()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(&receipt, now_epoch_ms());
        let _ = app.emit_to("main", "activity://updated", entry);
    }
    if !prefs(app).enabled {
        return;
    }
    let Some(shared) = SHARED.get() else { return };
    use std::sync::atomic::Ordering;
    if shared.pending.load(Ordering::Relaxed) >= QUEUE_LIMIT {
        return;
    }
    shared.pending.fetch_add(1, Ordering::Relaxed);
    let _ = shared.queue.send(receipt);
}

/// Returns recent activity entries, newest first.
pub fn activity_list() -> Vec<ActivityEntry> {
    activity_log()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .list()
}

/// Clears all entries from the in-memory Activity Log.
pub fn activity_clear(app: &AppHandle) {
    activity_log()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let _ = app.emit_to("main", "activity://updated", ());
}

/// The card the page should draw now (asked for once the page loads).
pub fn current() -> Option<Receipt> {
    SHARED.get()?.current.lock().ok()?.clone()
}

/// The page drew the current card, optionally reporting its measured logical height.
pub fn painted(height: Option<f64>) {
    if let Some(shared) = SHARED.get() {
        let _ = shared.painted.send(height);
    }
}

/// Pauses or resumes the active card's auto-hide timer while hovered.
pub fn set_hover(hovered: bool) {
    if let Some(shared) = SHARED.get() {
        let _ = shared.controls.send(CardControl::Hover(hovered));
    }
}

/// Dismisses the currently visible card immediately.
pub fn dismiss() {
    if let Some(shared) = SHARED.get() {
        let _ = shared.controls.send(CardControl::Dismiss);
    }
}

/// Dismisses the active card and brings the main window forward to the Activity Log.
pub fn open_log(app: &AppHandle) {
    dismiss();
    crate::tray::open_activity(app);
}

pub fn prefs(app: &AppHandle) -> NotificationPrefs {
    let s = crate::settings::load(app);
    NotificationPrefs {
        enabled: s.notify,
        sound: s.notify_sound,
        sound_id: s.notify_sound_id,
        volume: s.notify_volume.min(100),
    }
}

pub fn set_prefs(app: &AppHandle, p: NotificationPrefs) -> Result<(), String> {
    crate::settings::save(app, |s| {
        s.notify = p.enabled;
        s.notify_sound = p.sound;
        s.notify_sound_id = p.sound_id;
        s.notify_volume = p.volume.min(100);
    })
}

fn wait_while_visible(controls: &Receiver<CardControl>, duration: Duration) {
    let mut hovered = false;
    let mut deadline = Instant::now() + duration;
    loop {
        let msg = if hovered {
            match controls.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        } else {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            match controls.recv_timeout(remaining) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        match msg {
            Some(CardControl::Hover(true)) => hovered = true,
            Some(CardControl::Hover(false)) => {
                hovered = false;
                deadline = deadline.max(Instant::now() + HOVER_RELEASE_GRACE);
            }
            Some(CardControl::Dismiss) | None => return,
        }
    }
}

fn worker(
    app: AppHandle,
    jobs: Receiver<Receipt>,
    paints: Receiver<Option<f64>>,
    controls: Receiver<CardControl>,
) {
    use std::sync::atomic::Ordering;
    let shared = SHARED.get().expect("set before the worker starts");
    for receipt in jobs {
        shared.pending.fetch_sub(1, Ordering::Relaxed);
        let p = prefs(&app);
        // Respect focus assist / presentation mode, and a switch flipped
        // while this card waited.
        if !p.enabled || !platform::accepts_notifications() {
            continue;
        }
        let Some(window) = app.get_webview_window(LABEL) else {
            continue;
        };
        while paints.try_recv().is_ok() {}
        while controls.try_recv().is_ok() {}
        let tone = receipt.tone;
        *shared.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(receipt.clone());
        let _ = app.emit_to(LABEL, "receipt://show", receipt);
        let measured_height = match paints.recv_timeout(PAINT_DEADLINE) {
            Ok(h) => h,
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => continue,
        };
        place(&app, &window, clamp_height(measured_height));
        let _ = window.show();
        if p.sound && tone == Tone::Success {
            platform::play(sound(&p.sound_id), p.volume);
        }
        wait_while_visible(&controls, visible_duration(tone));
        let _ = window.hide();
    }
}

/// Bottom-right corner of the work area on the monitor under the cursor.
fn place(app: &AppHandle, window: &tauri::WebviewWindow, card_height: f64) {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|c| app.monitor_from_point(c.x, c.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let (w, h) = (
        snap(WIDTH + 2.0 * GUTTER, scale),
        snap(card_height + 2.0 * GUTTER, scale),
    );
    let _ = window.set_size(PhysicalSize::new(w.round() as u32, h.round() as u32));
    let inset = (MARGIN - GUTTER) * scale;
    let x = area.position.x as f64 + area.size.width as f64 - w - inset;
    let y = area.position.y as f64 + area.size.height as f64 - h - inset;
    let _ = window.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// Physical size of the smallest logical length >= `logical` that is a whole
/// number of physical pixels at `scale` (390 at 125 % gives 392 -> 490 px).
fn snap(logical: f64, scale: f64) -> f64 {
    (0..8)
        .map(|extra| (logical + extra as f64) * scale)
        .find(|px| (px - px.round()).abs() < 1e-6)
        .unwrap_or(logical * scale)
        .round()
}

/// Scales 16-bit PCM samples of a WAV in place. Other layouts pass through.
fn with_volume(wav: &[u8], volume: u8) -> Vec<u8> {
    let mut out = wav.to_vec();
    if volume >= 100 || wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return out;
    }
    let gain = (volume as f32 / 100.0).powi(2);
    let mut at = 12;
    let mut bits = 0u16;
    while at + 8 <= out.len() {
        let id = [out[at], out[at + 1], out[at + 2], out[at + 3]];
        let size =
            u32::from_le_bytes([out[at + 4], out[at + 5], out[at + 6], out[at + 7]]) as usize;
        let body = at + 8;
        if &id == b"fmt " && size >= 16 && body + 16 <= out.len() {
            bits = u16::from_le_bytes([out[body + 14], out[body + 15]]);
        }
        if &id == b"data" && bits == 16 {
            let end = (body + size).min(out.len());
            for s in out[body..end].chunks_exact_mut(2) {
                let v = i16::from_le_bytes([s[0], s[1]]) as f32 * gain;
                s.copy_from_slice(&(v as i16).to_le_bytes());
            }
            break;
        }
        at = body + size + (size & 1);
    }
    out
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
    use windows_sys::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_ACCEPTS_NOTIFICATIONS};

    pub fn accepts_notifications() -> bool {
        let mut state = 0;
        // If Windows cannot tell, show the card.
        let failed = unsafe { SHQueryUserNotificationState(&mut state) } != 0;
        failed || state == QUNS_ACCEPTS_NOTIFICATIONS
    }

    pub fn play(wav: &'static [u8], volume: u8) {
        if volume == 0 {
            return;
        }
        let sound = super::with_volume(wav, volume);
        std::thread::spawn(move || unsafe {
            PlaySoundW(
                sound.as_ptr().cast(),
                std::ptr::null_mut(),
                SND_MEMORY | SND_SYNC | SND_NODEFAULT,
            );
        });
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn accepts_notifications() -> bool {
        true
    }
    pub fn play(_wav: &'static [u8], _volume: u8) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(wav: &[u8]) -> Vec<i16> {
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        wav[data..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect()
    }

    #[test]
    fn window_sizes_are_whole_pixels_at_fractional_scales() {
        assert_eq!(snap(394.0, 1.0), 394.0);
        assert_eq!(snap(394.0, 1.25), 495.0); // 396 logical
        assert_eq!(snap(162.0, 1.25), 205.0); // 164 logical
        assert_eq!(snap(394.0, 1.5), 591.0);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let px = snap(394.0, scale);
            assert!((px / scale).fract() < 1e-9, "{scale}: {px}");
        }
    }

    #[test]
    fn sounds_are_16_bit_wav() {
        for (_, wav) in SOUNDS {
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        }
        assert_eq!(sound("nope"), SOUNDS[0].1);
    }

    #[test]
    fn volume_scales_samples_and_keeps_header() {
        let chime = SOUNDS[0].1;
        let full = samples(chime);
        let half = with_volume(chime, 50);
        assert_eq!(&half[..44], &chime[..44]);
        let quiet = samples(&half);
        let peak = |s: &[i16]| s.iter().map(|v| v.unsigned_abs()).max().unwrap();
        assert!(peak(&quiet) * 3 < peak(&full));
        assert_eq!(with_volume(chime, 100), chime);
        assert!(samples(&with_volume(chime, 0)).iter().all(|&v| v == 0));
    }

    #[test]
    fn activity_ring_buffer_keeps_newest_and_caps_at_limit() {
        let mut log = ActivityLog::default();
        for i in 0..(MAX_ACTIVITY_ENTRIES + 25) {
            log.record(
                &Receipt {
                    tone: Tone::Warning,
                    title: format!("Item {i}"),
                    body: format!("Body {i}"),
                },
                i as u64,
            );
        }
        let items = log.list();
        assert_eq!(items.len(), MAX_ACTIVITY_ENTRIES);
        assert_eq!(
            items.first().unwrap().title,
            format!("Item {}", MAX_ACTIVITY_ENTRIES + 24)
        );
        assert_eq!(items.last().unwrap().title, "Item 25");

        log.clear();
        assert!(log.list().is_empty());
    }

    #[test]
    fn card_height_clamps_and_issues_stay_longer_than_success() {
        assert_eq!(clamp_height(None), DEFAULT_HEIGHT);
        assert_eq!(clamp_height(Some(f64::NAN)), DEFAULT_HEIGHT);
        assert_eq!(clamp_height(Some(50.0)), MIN_HEIGHT);
        assert_eq!(clamp_height(Some(182.2)), 183.0);
        assert_eq!(clamp_height(Some(999.0)), MAX_HEIGHT);

        assert!(visible_duration(Tone::Warning) > visible_duration(Tone::Success));
        assert!(visible_duration(Tone::Failure) > visible_duration(Tone::Success));
    }

    #[test]
    fn wait_while_visible_dismisses_immediately() {
        let (tx, rx) = mpsc::channel();
        tx.send(CardControl::Dismiss).unwrap();
        let started = Instant::now();
        wait_while_visible(&rx, Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
