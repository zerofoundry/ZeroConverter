//! A wheel may only consume the snapshot captured for its own window.
use super::dto::BatchSubmissionRequestDto;
use crate::AppState;
use tauri::{State, WebviewWindow};

#[tauri::command]
pub fn wheel_source(window: WebviewWindow) -> Result<(Vec<String>, bool, [f64; 2]), String> {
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
