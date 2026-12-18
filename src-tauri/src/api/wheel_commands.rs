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
) -> Result<(), String> {
    #[cfg(windows)]
    {
        if window.label() != crate::wheel::LABEL || shapes.as_ref().is_some_and(|s| s.len() > 64) {
            return Err("invalid".into());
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
        let _ = (window, shapes);
        Err("unsupported".into())
    }
}

/// Why a wheel page gave up, for the diagnostics log (ZC_DEBUG_RENAME).
#[tauri::command]
pub fn wheel_log(message: String) {
    let short: String = message.chars().take(300).collect();
    crate::rename_convert::debug(&format!("wheel page: {short}"));
}

/// Runs off the main thread, so the wheel never waits behind other windows.
#[tauri::command]
pub async fn wheel_source(
    window: WebviewWindow,
) -> Result<(Vec<String>, bool, [f64; 2], u64, bool, bool), String> {
    #[cfg(windows)]
    {
        let current = crate::wheel::CURRENT.lock().map_err(|_| "busy")?;
        let session = current
            .as_ref()
            .filter(|s| s.label == window.label())
            .ok_or("expired")?;
        Ok((
            session
                .paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            session.snapshot.is_some(),
            session.anchor,
            session.opened,
            session.drag,
            session.quiet,
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Err("unsupported".into())
    }
}

#[tauri::command]
pub async fn wheel_submit(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request: BatchSubmissionRequestDto,
) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        let session = {
            let mut current = crate::wheel::CURRENT.lock().map_err(|_| "busy")?;
            if current.as_ref().is_none_or(|s| s.label != window.label()) {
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
        let _ = (window, state, request);
        Err("unsupported".into())
    }
}

#[cfg(any(windows, test))]
fn validate_sources(
    paths: &[std::path::PathBuf],
    clipboard: bool,
    request: &BatchSubmissionRequestDto,
) -> Result<(), String> {
    if paths.is_empty()
        || paths.len() != request.conversions.len()
        || (clipboard && paths.len() != 1)
    {
        return Err("invalid selection".into());
    }
    for (expected, item) in paths.iter().zip(&request.conversions) {
        if expected.to_str() != Some(item.input_path.as_str())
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
