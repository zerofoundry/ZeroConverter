// ==============================================================================
// OWNERSHIP:
//   Tracks conversion job state, lifecycle transitions, progress updates, event broadcasting, and output path reservations.
//
// DO NOT ADD:
//   - Conversion format logic
//   - Direct disk/file output writes
//   - Frontend DTO mapping
//   - UI state concerns
//
// NOTES:
//   Reservation conflicts use typed OutputReservationAttempt results, not string matching.
// ==============================================================================
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::app_error::AppError;
use crate::conversion::folder::PageProducer;
use crate::conversion::grouped::{GroupedWork, MAX_INPUTS};
use crate::conversion::pipeline::ConversionPipeline;
use crate::conversion::traits::ExecContext;
use crate::conversion::types::{ConversionRequest, ConversionResult};
use crate::jobs::admission;
use crate::jobs::events::{CoreJobEvent, JobBroadcaster};
use crate::jobs::types::{
    ConversionJob, JobFailure, JobFailureKind, JobKind, JobProgress, JobStage, JobStatus,
    OutputReservationAttempt, QueueStatus, QueueSummary,
};

/// Keep no more than one active job per logical core (minimum two).
/// Codec implementations may themselves use threads; this is an outer bound,
/// not a guarantee against all internal codec oversubscription.
fn default_job_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(2)
}

/// Disposes of a source file after its conversion succeeds and no other job
/// still needs it. Production wires the OS Recycle Bin; tests that recycle
/// pass their own. `JobManager::new` has none and keeps every original.
pub type Recycler = Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;

/// Size, last write and creation time: what tells a file that changed, or a
/// new save that took its name, from the one a job converted.
type FileStamp = (u64, Option<SystemTime>, Option<SystemTime>);

enum Work {
    Single(Arc<ConversionPipeline>),
    Grouped(GroupedWork),
}

struct HeldInput {
    _guard: zero_fs::InputGuard,
    path: PathBuf,
    stamp: FileStamp,
}

impl HeldInput {
    fn hold(path: &Path) -> Option<Self> {
        Some(Self {
            _guard: zero_fs::InputGuard::hold(path)?,
            path: path.to_owned(),
            stamp: file_stamp(path)?,
        })
    }
}

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file()
        .then(|| (meta.len(), meta.modified().ok(), meta.created().ok()))
}

pub struct JobManager {
    jobs: Mutex<HashMap<String, ConversionJob>>,
    cancellation_tokens: Mutex<HashMap<String, CancellationToken>>,
    /// All inputs of a grouped job must be held, or it must not start.
    input_guards: Mutex<HashMap<String, Arc<[HeldInput]>>>,
    recycler: Recycler,
    concurrency_semaphore: Arc<Semaphore>,
    memory_semaphore: Arc<Semaphore>,
    memory_budget_mib: u32,
    broadcaster: Arc<JobBroadcaster>,
}

impl JobManager {
    /// A manager that never disposes of an original: a request to send it to
    /// the Recycle Bin keeps the file and says so in the result. Production
    /// passes the real Recycle Bin through `with_recycler`.
    pub fn new(broadcaster: Arc<JobBroadcaster>) -> Self {
        Self::with_recycler(
            broadcaster,
            Arc::new(|_| Err("no Recycle Bin is configured".to_string())),
        )
    }

    pub fn with_recycler(broadcaster: Arc<JobBroadcaster>, recycler: Recycler) -> Self {
        let memory_budget_mib = admission::configured_memory_mib();
        Self {
            jobs: Mutex::new(HashMap::new()),
            cancellation_tokens: Mutex::new(HashMap::new()),
            input_guards: Mutex::new(HashMap::new()),
            recycler,
            concurrency_semaphore: Arc::new(Semaphore::new(default_job_concurrency())),
            memory_semaphore: Arc::new(Semaphore::new(memory_budget_mib as usize)),
            memory_budget_mib,
            broadcaster,
        }
    }

    pub fn add_listener(&self, listener: crate::jobs::events::Listener) {
        self.broadcaster.add_listener(listener);
    }

    pub fn submit_batch(
        self: &Arc<Self>,
        requests: Vec<ConversionRequest>,
        pipeline: Arc<ConversionPipeline>,
    ) -> Vec<String> {
        let batch_id = Uuid::new_v4().to_string();
        // Every input of the batch is registered before any job starts, so no
        // early output can take the name of an input queued after it.
        let ids: Vec<String> = requests
            .into_iter()
            .map(|req| self.create_job_in_batch(req, Some(batch_id.clone())))
            .collect();
        for id in &ids {
            self.enqueue(id.clone(), Work::Single(Arc::clone(&pipeline)), None);
        }
        self.broadcast_summary();
        ids
    }

    /// Retain a private temporary input through queueing and conversion.
    /// The owner cleans up after the queue releases its input guard.
    pub fn submit_temporary(
        self: &Arc<Self>,
        mut request: ConversionRequest,
        pipeline: Arc<ConversionPipeline>,
        owner: impl Send + 'static,
    ) -> String {
        if let Some(options) = request.options.as_object_mut() {
            options.remove("overwrite");
            options.remove("recycle_original");
        }
        let id = self.create_job(request);
        self.enqueue(id.clone(), Work::Single(pipeline), Some(Box::new(owner)));
        self.broadcast_summary();
        id
    }

    /// One source, one queue item and a new directory of ordered outputs.
    /// The factory validates and opens the input on a blocking worker.
    pub fn submit_folder(
        self: &Arc<Self>,
        mut request: ConversionRequest,
        open: impl FnOnce(&ConversionRequest) -> Result<Box<dyn PageProducer>, AppError>
            + Send
            + 'static,
    ) -> String {
        request.output_path.clear();
        let id = self.register(request, None, JobKind::Folder);
        self.enqueue(
            id.clone(),
            Work::Grouped(GroupedWork::Folder(Box::new(open))),
            None,
        );
        self.broadcast_summary();
        id
    }

    /// Assemble one new file from up to 200 ordered sources. The producer
    /// validates their contents and never receives a destination to write to.
    pub fn submit_assembly(
        self: &Arc<Self>,
        mut request: ConversionRequest,
        inputs: Vec<PathBuf>,
        produce: impl FnOnce(&[PathBuf], &ExecContext) -> Result<Vec<u8>, AppError> + Send + 'static,
    ) -> String {
        request.output_path.clear();
        if let Some(options) = request.options.as_object_mut() {
            options.remove("overwrite");
            options.remove("recycle_original");
        }
        // Reject invalid lists in validation without opening or retaining an
        // unbounded number of files during queue registration.
        let inputs: Arc<[PathBuf]> = if inputs.len() <= MAX_INPUTS
            && inputs.first().map(PathBuf::as_path) == Some(Path::new(&request.input_path))
        {
            inputs.into()
        } else {
            Arc::default()
        };
        let id = self.register(request, None, JobKind::Assembly(inputs.clone()));
        let work = GroupedWork::Assembly(inputs, Box::new(produce));
        self.enqueue(id.clone(), Work::Grouped(work), None);
        self.broadcast_summary();
        id
    }

    fn enqueue(self: &Arc<Self>, job_id: String, work: Work, owner: Option<Box<dyn Send>>) {
        let manager = Arc::clone(self);
        let semaphore = Arc::clone(&self.concurrency_semaphore);

        tokio::spawn(async move {
            // Scope the owner to the task, including early cancellation returns.
            // Never store it on a cloneable job or drop it under the jobs lock.
            let _owner = owner;
            // Tokens exist from creation, so a queued job can be cancelled
            // while waiting for either semaphore. No permit leaks on cancel.
            let token = manager.get_cancellation_token(&job_id);
            let _cpu_permit = tokio::select! {
                biased;
                _ = token.cancelled() => {
                    let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                    return;
                }
                slot = semaphore.acquire() => match slot {
                    Ok(slot) => slot,
                    Err(_) => {
                        let _ = manager.fail_job(&job_id, JobFailure {
                            stage: JobStage::Validate,
                            kind: JobFailureKind::Internal,
                            message: "CPU admission semaphore closed".to_owned(),
                        });
                        return;
                    }
                },
            };

            let req_data = {
                let jobs = manager.jobs.lock().unwrap();
                jobs.get(&job_id).map(|j| j.request.clone())
            };

            if let Some(request) = req_data {
                // Header-only probing runs off the async runtime. An
                // inaccessible or suspicious input consumes the whole
                // budget until pipeline validation rejects it.
                let budget = manager.memory_budget_mib;
                let cost = if let Work::Single(pipeline) = &work {
                    let admission_request = request.clone();
                    let needs_ffmpeg = pipeline
                        .registry()
                        .needs_ffmpeg(&request.family, &request.output_format.0);
                    tokio::task::spawn_blocking(move || {
                        admission::estimate_permits(&admission_request, budget, needs_ffmpeg)
                    })
                    .await
                    .unwrap_or(budget)
                } else {
                    // Until a producer can estimate its working set, admit one at a time.
                    budget
                };

                let _memory_permit = tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                        return;
                    }
                    slot = Arc::clone(&manager.memory_semaphore)
                        .acquire_many_owned(cost) => match slot {
                        Ok(slot) => slot,
                        Err(_) => {
                            let _ = manager.fail_job(&job_id, JobFailure {
                                stage: JobStage::Validate,
                                kind: JobFailureKind::Internal,
                                message: "Memory admission semaphore closed".to_owned(),
                            });
                            return;
                        }
                    },
                };

                if token.is_cancelled() {
                    let _ = manager.update_status(&job_id, JobStatus::Cancelled);
                    return;
                }
                if manager.update_status(&job_id, JobStatus::Pending).is_err() {
                    return;
                }
                // Both permits stay live through integrity / manifest work.
                match work {
                    Work::Single(pipeline) => {
                        let _ = pipeline.run(request, job_id, manager, token).await;
                    }
                    Work::Grouped(work) => work.run(request, job_id, manager, token).await,
                }
            }
        });
    }

    pub fn create_job(&self, request: ConversionRequest) -> String {
        self.create_job_in_batch(request, None)
    }

    pub(crate) fn create_job_in_batch(
        &self,
        request: ConversionRequest,
        batch_id: Option<String>,
    ) -> String {
        self.register(request, batch_id, JobKind::Single)
    }

    fn register(
        &self,
        request: ConversionRequest,
        batch_id: Option<String>,
        kind: JobKind,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let mut job = ConversionJob::new(id.clone(), request);
        job.batch_id = batch_id;
        job.kind = kind;
        let guards = job
            .inputs()
            .map(HeldInput::hold)
            .collect::<Option<Arc<[_]>>>();
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.insert(id.clone(), job);
            if let Some(guards) = guards {
                self.input_guards.lock().unwrap().insert(id.clone(), guards);
            }
        }
        // Create before submit_batch spawns: cancel_job must work in Queued.
        self.cancellation_tokens
            .lock()
            .unwrap()
            .insert(id.clone(), CancellationToken::new());
        id
    }

    /// Check metadata off the jobs lock, while all handles are still held.
    pub(crate) fn check_guarded_inputs(&self, id: &str) -> Result<u64, AppError> {
        let inputs = self
            .input_guards
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| {
                AppError::Io(
                    "Could not protect the input. Close other writers and try again.".into(),
                )
            })?;
        inputs.iter().try_fold(0u64, |sum, input| {
            if file_stamp(&input.path) != Some(input.stamp) {
                return Err(AppError::Validate(format!(
                    "The input changed. Select {} again.",
                    input.path.display()
                )));
            }
            sum.checked_add(input.stamp.0)
                .ok_or_else(|| AppError::Validate("The selected inputs are too large.".into()))
        })
    }

    /// Releases this job's input guard and, if no other queued or running job
    /// still reads the same input file, returns the path and recycler so the
    /// caller can send the source to the Recycle Bin. Inputs are compared by
    /// their resolved paths (`sub\..\a.wav` and `A.WAV` are one file), which
    /// reads the disk: call it off the async runtime.
    ///
    /// The returned recycler keeps the source, with the reason, when the job
    /// could not hold it, or when its size or times changed since: a newer
    /// save than the one converted stays where it is.
    pub fn take_recyclable_input(&self, id: &str) -> Option<(std::path::PathBuf, Recycler)> {
        let (input, others, stamp) = {
            let mut jobs = self.jobs.lock().unwrap();
            let input = {
                let job = jobs.get_mut(id)?;
                if job.is_assembly() || job.is_folder() {
                    return None;
                }
                job.input_released = true;
                job.request.input_path.clone()
            };
            let stamp = self
                .input_guards
                .lock()
                .unwrap()
                .remove(id)
                .and_then(|inputs| inputs.first().map(|input| input.stamp));
            let others: Vec<PathBuf> = jobs
                .values()
                .filter(|other| {
                    other.id != id && !other.status.is_terminal() && !other.input_released
                })
                .flat_map(|other| other.inputs().map(Path::to_owned))
                .collect();
            (std::path::PathBuf::from(input), others, stamp)
        };
        let still_needed = others
            .iter()
            .any(|other| crate::conversion::output_naming::is_same_file(&input, other));
        if still_needed {
            return None;
        }
        let recycler = Arc::clone(&self.recycler);
        let checked: Recycler = Arc::new(move |path| match stamp {
            None => Err("it was open in another program during conversion".to_string()),
            Some(stamp) if file_stamp(path) != Some(stamp) => {
                Err("it changed during conversion".to_string())
            }
            Some(_) => recycler(path),
        });
        Some((input, checked))
    }

    pub fn get_job(&self, id: &str) -> Option<ConversionJob> {
        let jobs = self.jobs.lock().unwrap();
        jobs.get(id).cloned()
    }

    pub fn list_all_jobs(&self) -> Vec<ConversionJob> {
        let jobs = self.jobs.lock().unwrap();
        let mut list: Vec<_> = jobs.values().cloned().collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub fn get_queue_summary(&self) -> QueueSummary {
        let jobs = self.jobs.lock().unwrap();
        let mut summary = QueueSummary {
            status: QueueStatus::Idle,
            total: jobs.len(),
            queued: 0,
            running: 0,
            completed: 0,
            failed: 0,
            cancelled: 0,
        };

        for job in jobs.values() {
            match job.status {
                JobStatus::Queued => summary.queued += 1,
                JobStatus::Pending | JobStatus::Running => summary.running += 1,
                JobStatus::Completed => summary.completed += 1,
                JobStatus::Failed => summary.failed += 1,
                JobStatus::Cancelled => summary.cancelled += 1,
            }
        }

        if summary.running > 0 {
            summary.status = QueueStatus::Active;
        } else if summary.total > 0
            && summary.total == (summary.completed + summary.failed + summary.cancelled)
        {
            summary.status = QueueStatus::Completed;
        }

        summary
    }

    pub fn broadcast_summary(&self) {
        let summary = self.get_queue_summary();
        self.broadcaster
            .broadcast(CoreJobEvent::QueueSummaryChanged { summary });
    }

    pub fn try_reserve_output_path(
        &self,
        id: &str,
        path: &str,
    ) -> Result<OutputReservationAttempt, AppError> {
        let key = std::path::Path::new(path)
            .to_string_lossy()
            .to_lowercase()
            .replace("\\", "/");

        let mut jobs = self.jobs.lock().unwrap();
        let batch_id = jobs.get(id).and_then(|j| j.batch_id.clone());

        for job in jobs.values() {
            // A finished job of this batch wrote its output: a later job of the
            // batch must not replace it, even when the user chose Overwrite.
            // Files that existed before the batch are not covered here.
            if job.id != id
                && batch_id.is_some()
                && job.batch_id == batch_id
                && job.status == JobStatus::Completed
            {
                let written = job
                    .result
                    .as_ref()
                    .and_then(|r| r.output_path.as_deref())
                    .unwrap_or(&job.request.output_path);
                if written.to_lowercase().replace('\\', "/") == key {
                    return Ok(OutputReservationAttempt::Protected);
                }
            }
            let same_batch = batch_id.is_some() && job.batch_id == batch_id;
            // Inputs of this batch stay protected until the whole batch ends,
            // not just while their own job runs.
            if job.id != id && (same_batch || !job.status.is_terminal()) {
                // Same file under another spelling (`sub\..\a.png`): the
                // resolved paths are compared only when the names match.
                let protected = |input: &Path| {
                    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_ascii_lowercase());
                    input.to_string_lossy().to_lowercase().replace('\\', "/") == key
                        || name(input) == name(std::path::Path::new(path))
                            && crate::conversion::output_naming::is_same_file(
                                input,
                                std::path::Path::new(path),
                            )
                };
                if job.inputs().any(protected) {
                    return Ok(OutputReservationAttempt::Protected);
                }
            }
            if job.id != id && !job.status.is_terminal() {
                if let Some(ref res) = job.reserved_output_path {
                    // A file cannot be an ancestor of a folder or vice versa.
                    // Compare components so 'book' and 'booklet' remain independent.
                    let reserved = std::path::Path::new(res);
                    let candidate = std::path::Path::new(&key);
                    if reserved.starts_with(candidate) || candidate.starts_with(reserved) {
                        // An earlier item of this batch, still running: the
                        // later one takes the next free name, as it does once
                        // that item is done. Another batch's is a conflict.
                        if same_batch {
                            return Ok(OutputReservationAttempt::Protected);
                        }
                        return Ok(OutputReservationAttempt::AlreadyReserved);
                    }
                }
            }
        }

        if let Some(job) = jobs.get_mut(id) {
            job.reserved_output_path = Some(key);
            Ok(OutputReservationAttempt::Reserved)
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn reserve_output_path(&self, id: &str, path: &str) -> Result<(), AppError> {
        match self.try_reserve_output_path(id, path)? {
            OutputReservationAttempt::Reserved => Ok(()),
            OutputReservationAttempt::AlreadyReserved => Err(AppError::Validate(format!(
                "Output path is already reserved by another active conversion job: {}",
                path
            ))),
            OutputReservationAttempt::Protected => Err(AppError::Validate(format!(
                "Output path is the input of another conversion job: {}",
                path
            ))),
        }
    }

    pub fn update_planned_request(
        &self,
        id: &str,
        request: &ConversionRequest,
    ) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get_mut(id) {
            job.request = request.clone();
            Ok(())
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn update_status(&self, id: &str, status: JobStatus) -> Result<(), AppError> {
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                if job.status.can_transition_to(status) {
                    job.status = status;
                    job.updated_at = self.now();

                    if status.is_terminal() {
                        job.reserved_output_path = None;
                        let mut tokens = self.cancellation_tokens.lock().unwrap();
                        tokens.remove(id);
                        self.input_guards.lock().unwrap().remove(id);
                    }
                } else {
                    return Err(AppError::Execute(format!(
                        "Invalid state transition from {:?} to {:?}",
                        job.status, status
                    )));
                }
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast status change
        self.broadcaster.broadcast(CoreJobEvent::StatusChanged {
            id: id.to_string(),
            status: format!("{:?}", status),
        });

        if status == JobStatus::Running {
            self.broadcaster
                .broadcast(CoreJobEvent::JobStarted { id: id.to_string() });
        }

        self.broadcast_summary();
        Ok(())
    }

    pub fn update_progress(&self, id: &str, progress: JobProgress) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get_mut(id) {
            if !job.status.is_terminal() {
                job.progress = progress.clone();
                job.updated_at = self.now();

                self.broadcaster.broadcast(CoreJobEvent::ProgressUpdated {
                    id: id.to_string(),
                    progress,
                });

                Ok(())
            } else {
                Err(AppError::Execute(format!(
                    "Cannot update progress of terminal job {}",
                    id
                )))
            }
        } else {
            Err(AppError::Execute(format!("Job {} not found", id)))
        }
    }

    pub fn finalize_job(&self, id: &str, result: ConversionResult) -> Result<(), AppError> {
        self.finish_outputs(id, result, Vec::new())
    }

    pub(crate) fn finish_outputs(
        &self,
        id: &str,
        result: ConversionResult,
        paths: Vec<String>,
    ) -> Result<(), AppError> {
        let status = if result.success {
            JobStatus::Completed
        } else {
            JobStatus::Failed
        };
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                job.status = status;
                job.result = Some(result.clone());
                job.output_paths = paths;
                job.failure = None; // Reset failure state on success or finalization
                job.reserved_output_path = None;
                job.updated_at = self.now();

                let mut tokens = self.cancellation_tokens.lock().unwrap();
                tokens.remove(id);
                self.input_guards.lock().unwrap().remove(id);
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast completion
        self.broadcaster.broadcast(CoreJobEvent::Completed {
            id: id.to_string(),
            result,
        });

        self.broadcast_summary();
        Ok(())
    }

    pub fn fail_job(&self, id: &str, failure: JobFailure) -> Result<(), AppError> {
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(id) {
                job.status = JobStatus::Failed;
                job.failure = Some(failure.clone());
                job.result = Some(ConversionResult {
                    success: false,
                    output_path: None,
                    message: failure.message.clone(),
                    input_integrity: None,
                    output_integrity: None,
                });
                job.reserved_output_path = None;
                job.updated_at = self.now();

                let mut tokens = self.cancellation_tokens.lock().unwrap();
                tokens.remove(id);
                self.input_guards.lock().unwrap().remove(id);
            } else {
                return Err(AppError::Execute(format!("Job {} not found", id)));
            }
        }

        // Broadcast failure
        self.broadcaster.broadcast(CoreJobEvent::Failed {
            id: id.to_string(),
            failure,
        });

        self.broadcast_summary();
        Ok(())
    }

    pub fn get_cancellation_token(&self, id: &str) -> CancellationToken {
        let mut tokens = self.cancellation_tokens.lock().unwrap();
        tokens.entry(id.to_string()).or_default().clone()
    }

    pub fn cancel_job(&self, id: &str) -> Result<(), AppError> {
        let tokens = self.cancellation_tokens.lock().unwrap();
        if let Some(token) = tokens.get(id) {
            token.cancel();
            Ok(())
        } else {
            Ok(())
        }
    }

    /// Jobs that have not ended yet.
    pub fn unfinished(&self) -> usize {
        let summary = self.get_queue_summary();
        summary.queued + summary.running
    }

    /// Cancels every unfinished job, then waits (at most `wait`) until each
    /// has stopped and taken its scratch folder and FFmpeg process with it.
    pub fn cancel_all(&self, wait: std::time::Duration) {
        for token in self.cancellation_tokens.lock().unwrap().values() {
            token.cancel();
        }
        let end = std::time::Instant::now() + wait;
        while self.unfinished() > 0 && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    pub fn purge_terminal_jobs(&self) -> Result<(), AppError> {
        let mut jobs = self.jobs.lock().unwrap();
        let mut tokens = self.cancellation_tokens.lock().unwrap();

        let terminal_ids: Vec<String> = jobs
            .values()
            .filter(|j| j.status.is_terminal())
            .map(|j| j.id.clone())
            .collect();

        for id in terminal_ids {
            jobs.remove(&id);
            tokens.remove(&id);
            self.input_guards.lock().unwrap().remove(&id);
        }

        drop(jobs);
        drop(tokens);

        self.broadcast_summary();
        Ok(())
    }

    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
