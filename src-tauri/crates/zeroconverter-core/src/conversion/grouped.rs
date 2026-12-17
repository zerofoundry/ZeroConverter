//! One queue item, one final move. A page set and an assembled file share
//! admission, source protection, planning, staging and terminal semantics.
use super::folder::{OpenPages, Selection};
use super::pipeline::progress_reporter;
use super::traits::ExecContext;
use super::types::{ConversionRequest, ConversionResult, FileIntegrityDto, LARGE_INPUT_BYTES};
use crate::app_error::AppError;
use crate::jobs::{JobManager, JobStage, JobStatus, OutputReservationAttempt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zero_fs::{Clobber, TempWorkspace};

pub(crate) const MAX_INPUTS: usize = 200;
type Assembler = Box<dyn FnOnce(&[PathBuf], &ExecContext) -> Result<Vec<u8>, AppError> + Send>;

pub(crate) enum GroupedWork {
    Folder(OpenPages),
    Assembly(Arc<[PathBuf]>, Assembler),
}

impl GroupedWork {
    pub(crate) async fn run(
        self,
        request: ConversionRequest,
        id: String,
        manager: Arc<JobManager>,
        token: CancellationToken,
    ) {
        if manager.update_status(&id, JobStatus::Running).is_err() {
            return;
        }
        let ctx = ExecContext {
            token: Some(token),
            progress: Some(progress_reporter(manager.clone(), id.clone())),
        };
        let worker = manager.clone();
        let job = id.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut stage = JobStage::Validate;
            let result = self.convert(request, &job, &worker, &ctx, &mut stage);
            (stage, result)
        })
        .await;
        let (stage, result) = result.unwrap_or_else(|err| {
            (
                JobStage::Execute,
                Err(AppError::Execute(format!(
                    "Conversion worker failed: {err}"
                ))),
            )
        });
        let _ = match result {
            Ok((result, paths)) => manager.finish_outputs(&id, result, paths),
            Err(AppError::Cancelled) => manager.update_status(&id, JobStatus::Cancelled),
            Err(error) => manager.fail_job(&id, error.to_failure(stage)),
        };
    }

    fn convert(
        self,
        mut request: ConversionRequest,
        id: &str,
        manager: &JobManager,
        ctx: &ExecContext,
        stage: &mut JobStage,
    ) -> Result<(ConversionResult, Vec<String>), AppError> {
        enum Output {
            Pages(Selection),
            File(Arc<[PathBuf]>, Assembler),
        }
        ctx.check_cancelled()?;
        let extension = request.output_format.0.as_str();
        let suffix = match &self {
            Self::Folder(_) => "",
            Self::Assembly(inputs, _) => {
                if inputs.is_empty() {
                    return Err(AppError::Validate(format!(
                        "Select 1 to {MAX_INPUTS} files, starting with the requested source."
                    )));
                }
                match extension {
                    "pdf" => ".pdf",
                    "txt" => ".txt",
                    _ => {
                        return Err(AppError::Validate(
                            "Choose PDF or TXT for the assembled file.".into(),
                        ))
                    }
                }
            }
        };
        let input_size = manager.check_guarded_inputs(id)?;
        if input_size > LARGE_INPUT_BYTES && !request.large_confirmed() {
            return Err(AppError::ConsentRequired { bytes: input_size });
        }
        let output = match self {
            Self::Folder(open) => Output::Pages(Selection::validate(&request, ctx, open)?),
            Self::Assembly(inputs, produce) => Output::File(inputs, produce),
        };
        ctx.check_cancelled()?;
        *stage = JobStage::Plan;
        let destination = plan(&request, id, manager, suffix)?;
        request.output_path = destination.to_string_lossy().into_owned();
        manager.update_planned_request(id, &request)?;
        let parent = destination
            .parent()
            .ok_or_else(|| AppError::Validate("Missing output folder.".into()))?;
        *stage = JobStage::Execute;
        // The file producer validates and returns bytes in memory. Delay its
        // scratch directory until validation and encoding have succeeded.
        let workspace;
        let staged;
        let (total, paths, message) = match output {
            Output::Pages(selection) => {
                workspace = TempWorkspace::create(parent).map_err(io_error)?;
                staged = workspace.path().join("ready");
                let (total, paths) = selection.stage(&staged, &destination, extension, ctx)?;
                let message = format!("Saved {} pages.", paths.len());
                (total, paths, message)
            }
            Output::File(inputs, produce) => {
                ctx.report(0.0, "Preparing inputs");
                ctx.check_cancelled()?;
                let bytes = produce(&inputs, ctx)?;
                ctx.check_cancelled()?;
                if bytes.is_empty() {
                    return Err(AppError::Execute(
                        "The conversion produced an empty file.".into(),
                    ));
                }
                workspace = TempWorkspace::create(parent).map_err(io_error)?;
                staged = workspace.path().join("ready");
                zero_fs::write_output(&staged, &bytes, Clobber::Never).map_err(io_error)?;
                ctx.report(100.0, "Prepared output");
                (bytes.len() as u64, Vec::new(), "Saved file.".to_string())
            }
        };
        manager.check_guarded_inputs(id)?;
        ctx.check_cancelled()?;
        // No merge or overwrite if the destination appeared during conversion.
        // Cancellation cannot invalidate a result after the move succeeds.
        zero_fs::commit(&staged, &destination, Clobber::Never).map_err(io_error)?;
        Ok((
            ConversionResult {
                success: true,
                output_path: Some(request.output_path),
                message,
                input_integrity: Some(FileIntegrityDto {
                    byte_size: input_size,
                }),
                output_integrity: Some(FileIntegrityDto { byte_size: total }),
            },
            paths,
        ))
    }
}

fn plan(
    request: &ConversionRequest,
    id: &str,
    manager: &JobManager,
    suffix: &str,
) -> Result<PathBuf, AppError> {
    let root = Path::new(&request.output_root);
    let stem = Path::new(&request.input_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.ends_with(['.', ' ']) && !s.contains(':'))
        .ok_or_else(|| AppError::Validate("Choose a source with a valid output name.".into()))?;
    for i in 0..=zero_fs::MAX_AUTO_RENAME_ATTEMPTS {
        let name = if i == 0 {
            format!("{stem}{suffix}")
        } else {
            format!("{stem} ({i}){suffix}")
        };
        let path = zero_fs::ensure_within_root(root, Path::new(&name))
            .map_err(|e| AppError::Validate(e.to_string()))?;
        if !path.try_exists().map_err(io_error)?
            && manager.try_reserve_output_path(id, &path.to_string_lossy())?
                == OutputReservationAttempt::Reserved
        {
            return Ok(path);
        }
    }
    Err(AppError::Validate(
        "No free output name. Choose another destination.".into(),
    ))
}

pub(super) fn io_error(error: std::io::Error) -> AppError {
    AppError::Io(format!("Could not save the output: {error}"))
}

#[cfg(test)]
#[path = "assembly_tests.rs"]
mod tests;
