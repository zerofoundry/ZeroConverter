//! The wheel's shortcuts, and the snapshot each wheel window may consume.
use super::dto::BatchSubmissionRequestDto;
use crate::AppState;
use tauri::{AppHandle, State, WebviewWindow};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct WheelShortcutsDto {
    pub enabled: bool,
    /// Empty turns a trigger off.
    pub files: String,
    pub clipboard: String,
    pub mouse: String,
    pub drag: String,
}

#[derive(serde::Serialize)]
pub struct WheelStatusDto {
    #[serde(flatten)]
    pub shortcuts: WheelShortcutsDto,
    pub files_ok: bool,
    pub clipboard_ok: bool,
}

#[cfg(windows)]
fn status(app: &AppHandle, held: [bool; 2]) -> WheelStatusDto {
    let s = crate::settings::load(app);
    WheelStatusDto {
        shortcuts: WheelShortcutsDto {
            enabled: s.wheel,
            files: s.wheel_files,
            clipboard: s.wheel_clipboard,
            mouse: s.wheel_mouse,
            drag: s.wheel_drag_key,
        },
        files_ok: held[0],
        clipboard_ok: held[1],
    }
}

// These wait for the wheel thread, so they run off the main thread.
#[tauri::command]
pub async fn wheel_status(app: AppHandle) -> Result<WheelStatusDto, String> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || status(&app, crate::wheel::reload()))
            .await
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("unsupported".into())
    }
}

#[tauri::command]
pub async fn wheel_configure(
    app: AppHandle,
    shortcuts: WheelShortcutsDto,
) -> Result<WheelStatusDto, String> {
    #[cfg(windows)]
    {
        let invalid = [&shortcuts.files, &shortcuts.clipboard]
            .into_iter()
            .any(|keys| !keys.is_empty() && crate::wheel::parse(keys).is_none())
            || crate::wheel_input::parse_button(&shortcuts.mouse).is_none()
            || crate::wheel_input::parse_drag_key(&shortcuts.drag).is_none();
        if invalid || (!shortcuts.files.is_empty() && shortcuts.files == shortcuts.clipboard) {
            return Err(crate::i18n::tr("wheel.conflict", &[]));
        }
        tokio::task::spawn_blocking(move || {
            crate::settings::save(&app, |s| {
                s.wheel = shortcuts.enabled;
                s.wheel_files = shortcuts.files;
                s.wheel_clipboard = shortcuts.clipboard;
                s.wheel_mouse = shortcuts.mouse;
                s.wheel_drag_key = shortcuts.drag;
            })?;
            let held = crate::wheel::apply(&app, &crate::settings::load(&app));
            crate::tray::refresh(&app);
            Ok(status(&app, held))
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (app, shortcuts);
        Err("unsupported".into())
    }
}

#[tauri::command]
pub async fn wheel_suspend(suspended: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || crate::wheel::suspend(suspended))
            .await
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = suspended;
        Err("unsupported".into())
    }
}

/// One visible part of the wheel in window pixels.
#[derive(serde::Deserialize)]
pub struct ShapeDto {
    pub round: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Only the drawn parts of the wheel are shown and take clicks. `null`: the
/// whole window. An empty list: nothing. Off the main thread: setting a
/// region waits for it.
#[tauri::command]
pub async fn wheel_region(
    window: WebviewWindow,
    shapes: Option<Vec<ShapeDto>>,
    opened: Option<u64>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        if window.label() != crate::wheel::LABEL || shapes.as_ref().is_some_and(|s| s.len() > 64) {
            return Err("invalid".into());
        }
        // A late call from a wheel that a newer press replaced must not hide
        // the new wheel or show the old one at the new place. Once no wheel
        // is open, only emptying the window is still wanted.
        let blank = shapes.as_ref().is_some_and(|s| s.is_empty());
        let stale = match crate::wheel::CURRENT.lock().map_err(|_| "busy")?.as_ref() {
            Some(s) => opened.is_some_and(|o| o != s.opened),
            None => !blank,
        };
        if stale {
            return Ok(());
        }
        let shapes: Option<Vec<_>> = shapes.map(|list| {
            list.into_iter()
                .map(|s| crate::wheel::Shape {
                    round: s.round,
                    rect: [s.left, s.top, s.right, s.bottom],
                })
                .collect()
        });
        crate::wheel::set_region(shapes.as_deref());
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (window, shapes, opened);
        Err("unsupported".into())
    }
}

/// Why a wheel page gave up, for the diagnostics log (ZC_DEBUG_RENAME).
#[tauri::command]
pub fn wheel_log(message: String) {
    let short: String = message.chars().take(300).collect();
    crate::rename_convert::debug(&format!("wheel page: {short}"));
}

/// One opening, as the page sees it.
#[derive(serde::Serialize)]
pub struct WheelSourceDto {
    pub paths: Vec<String>,
    /// The file under the pointer, when it was found.
    pub hit: Option<String>,
    pub clipboard: bool,
    pub anchor: [f64; 2],
    pub opened: u64,
    pub drag: bool,
    pub quiet: bool,
    /// The folder a clipboard picture goes to, when Alt+V was pressed in one.
    pub folder: Option<String>,
}

/// Runs off the main thread, so the wheel never waits behind other windows.
#[tauri::command]
pub async fn wheel_source(window: WebviewWindow) -> Result<WheelSourceDto, String> {
    #[cfg(windows)]
    {
        let current = crate::wheel::CURRENT.lock().map_err(|_| "busy")?;
        let session = current
            .as_ref()
            .filter(|s| s.label == window.label())
            .ok_or("expired")?;
        let text = |p: &std::path::PathBuf| p.to_string_lossy().into_owned();
        Ok(WheelSourceDto {
            paths: session.paths.iter().map(text).collect(),
            hit: session.hit.as_ref().map(text),
            clipboard: session.snapshot.is_some(),
            anchor: session.anchor,
            opened: session.opened,
            drag: session.drag,
            quiet: session.quiet,
            folder: session.folder.as_ref().map(text),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Err("unsupported".into())
    }
}

/// Opens Settings at Video, when a wheel target needs FFmpeg first.
#[tauri::command]
pub fn wheel_open_settings(app: AppHandle, section: String) {
    if section == "video" {
        crate::tray::open_settings(&app, "video");
    }
}

#[tauri::command]
pub async fn wheel_submit(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request: BatchSubmissionRequestDto,
    opened: u64,
) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        let session = {
            let mut current = crate::wheel::CURRENT.lock().map_err(|_| "busy")?;
            // A prompt can outlive its wheel: its answer must not use up the
            // files of a wheel opened meanwhile.
            if current
                .as_ref()
                .is_none_or(|s| s.label != window.label() || s.opened != opened)
            {
                return Err("expired".into());
            }
            current.take().ok_or("expired")?
        };
        validate_sources(&session.paths, session.snapshot.is_some(), &request)?;
        let mut jobs = request
            .conversions
            .iter()
            .map(|item| {
                super::bridge::map_submit_dto_to_request(item, &state.pipeline)
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(owner) = session.snapshot {
            let job = jobs.pop().ok_or("missing image")?;
            Ok(vec![state.jobs.submit_temporary(
                job,
                state.pipeline.clone(),
                owner,
            )])
        } else {
            Ok(state.jobs.submit_batch(jobs, state.pipeline.clone()))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state, request, opened);
        Err("unsupported".into())
    }
}

#[cfg(any(windows, test))]
fn validate_sources(
    paths: &[std::path::PathBuf],
    clipboard: bool,
    request: &BatchSubmissionRequestDto,
) -> Result<(), String> {
    // The page may convert part of the capture: the file under the pointer
    // when the selection mixes kinds. Never a file that was not captured.
    let mut seen = std::collections::HashSet::new();
    if paths.is_empty()
        || request.conversions.is_empty()
        || request.conversions.len() > paths.len()
        || (clipboard && paths.len() != 1)
    {
        return Err("invalid selection".into());
    }
    for item in &request.conversions {
        let captured = paths
            .iter()
            .any(|p| p.to_str() == Some(item.input_path.as_str()));
        if !captured
            || !seen.insert(item.input_path.as_str())
            || item.options.get("overwrite").is_some_and(|v| v != false)
            || item
                .options
                .get("recycle_original")
                .is_some_and(|v| v != false)
        {
            return Err("invalid source or disposition".into());
        }
        match (clipboard, item.output_folder.as_deref()) {
            (false, None) => {}
            (true, Some(folder))
                if std::path::Path::new(folder).is_absolute()
                    && std::path::Path::new(folder).is_dir() => {}
            _ => return Err("invalid destination".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wheel_checks_ownership_and_never_recycles_the_input() {
        let paths = ["one.png".into()];
        let mut req: BatchSubmissionRequestDto = serde_json::from_value(
            serde_json::json!({"conversions":[{"input_path":"one.png","output_format":"webp"}]}),
        )
        .unwrap();
        assert!(validate_sources(&paths, false, &req).is_ok());
        let two: [std::path::PathBuf; 2] = ["one.png".into(), "two.mp4".into()];
        assert!(
            validate_sources(&two, false, &req).is_ok(),
            "part of the capture"
        );
        let twice: BatchSubmissionRequestDto = serde_json::from_value(serde_json::json!({"conversions":[
            {"input_path":"one.png","output_format":"webp"},{"input_path":"one.png","output_format":"jpg"}]}))
        .unwrap();
        assert!(
            validate_sources(&two, false, &twice).is_err(),
            "a file twice"
        );
        assert!(validate_sources(&paths, true, &req).is_err());
        assert!(validate_sources(&["other.png".into()], false, &req).is_err());
        assert!(validate_sources(&[], false, &req).is_err());
        req.conversions[0]
            .options
            .insert("recycle_original".into(), true.into());
        assert!(validate_sources(&paths, false, &req).is_err());
        req.conversions[0].options.clear();
        req.conversions[0]
            .options
            .insert("overwrite".into(), true.into());
        assert!(validate_sources(&paths, false, &req).is_err());
    }
}
