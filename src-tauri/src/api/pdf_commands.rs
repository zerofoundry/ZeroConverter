//! Explicit PDF operations never enter rename or watched-folder routing.
use crate::core::{
    app_error::AppError,
    pdf::actions::{self, Capabilities, Inspection, Request},
};
use crate::AppState;
use std::path::PathBuf;
use tauri::{State, WebviewWindow};

#[tauri::command]
pub async fn pdf_capabilities() -> Result<Capabilities, AppError> {
    tokio::task::spawn_blocking(actions::capabilities)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))
}

#[tauri::command]
pub async fn pdf_inspect(
    window: WebviewWindow,
    inputs: Vec<PathBuf>,
    pdf: bool,
) -> Result<Inspection, AppError> {
    check_source(window.label(), &inputs, false)?;
    tokio::task::spawn_blocking(move || actions::inspect(&inputs, pdf))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

#[tauri::command]
pub async fn pdf_submit(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request: Request,
) -> Result<String, AppError> {
    let label = window.label().to_owned();
    check_source(&label, &request.inputs, false)?;
    let jobs = state.jobs.clone();
    tokio::task::spawn_blocking(move || {
        let inputs = request.inputs.clone();
        actions::submit_checked(&jobs, request, || check_source(&label, &inputs, true))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

fn check_source(label: &str, inputs: &[PathBuf], consume: bool) -> Result<(), AppError> {
    if label != "main" {
        #[cfg(windows)]
        {
            let mut current = crate::wheel::CURRENT
                .lock()
                .map_err(|_| AppError::Internal("Wheel unavailable".into()))?;
            let session = current
                .as_ref()
                .filter(|s| s.label == label && s.snapshot.is_none())
                .ok_or_else(|| AppError::Validate("No active file selection.".into()))?;
            let mut expected = session.paths.clone();
            let mut actual = inputs.to_vec();
            expected.sort();
            actual.sort();
            if actual.is_empty() || actual != expected {
                return Err(AppError::Validate("Selection changed.".into()));
            }
            if consume {
                current.take();
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (inputs, consume);
            return Err(AppError::Validate(
                "Open PDF tools from the main window.".into(),
            ));
        }
    }
    Ok(())
}
