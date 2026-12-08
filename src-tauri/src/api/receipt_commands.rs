// ==============================================================================
// OWNERSHIP:
//   Commands for desktop notification cards and the Activity Log: preferences,
//   preview, cards the main window asks for, card interactions, and log read/clear.
// ==============================================================================
use crate::receipt::{self, ActivityEntry, NotificationPrefs, Receipt, Tone};
use tauri::AppHandle;

#[tauri::command]
pub fn notification_prefs(app: AppHandle) -> NotificationPrefs {
    receipt::prefs(&app)
}

#[tauri::command]
pub fn set_notification_prefs(app: AppHandle, prefs: NotificationPrefs) -> Result<(), String> {
    receipt::set_prefs(&app, prefs)
}

#[tauri::command]
pub fn preview_notification(app: AppHandle) {
    receipt::show_preview(
        &app,
        Receipt {
            tone: Tone::Success,
            title: "photo.png → photo.webp".into(),
            body: crate::i18n::tr("rename.converted", &[("time", "106 ms")]),
        },
    );
}

#[tauri::command]
pub fn show_receipt(app: AppHandle, receipt: Receipt) {
    receipt::show(&app, receipt);
}

#[tauri::command]
pub fn receipt_current() -> Option<Receipt> {
    receipt::current()
}

#[tauri::command]
pub fn receipt_painted(height: Option<f64>) {
    receipt::painted(height);
}

#[tauri::command]
pub fn receipt_set_hover(hovered: bool) {
    receipt::set_hover(hovered);
}

#[tauri::command]
pub fn receipt_dismiss() {
    receipt::dismiss();
}

#[tauri::command]
pub fn receipt_open_log(app: AppHandle) {
    receipt::open_log(&app);
}

#[tauri::command]
pub fn activity_list() -> Vec<ActivityEntry> {
    receipt::activity_list()
}

#[tauri::command]
pub fn activity_clear(app: AppHandle) {
    receipt::activity_clear(&app);
}

#[tauri::command]
pub fn take_activity_request() -> bool {
    crate::tray::take_activity_request()
}
