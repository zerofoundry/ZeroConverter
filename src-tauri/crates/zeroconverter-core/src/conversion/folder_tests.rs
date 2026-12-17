use super::*;
use crate::conversion::types::LARGE_INPUT_BYTES;
use crate::conversion::types::{AssetFamily, OutputFormat};
use crate::jobs::{ConversionJob, CoreJobEvent, JobBroadcaster, JobFailureKind};
use crate::jobs::{JobManager, JobStage, JobStatus, OutputReservationAttempt};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

type Renderer = Box<dyn FnMut(u32) -> Result<Vec<u8>, AppError>>;
struct Pages(u32, Renderer);

impl PageProducer for Pages {
    fn page_count(&self) -> u32 {
        self.0
    }
    fn render(&mut self, index: u32) -> Result<Vec<u8>, AppError> {
        self.1(index)
    }
}

fn fixture() -> (tempfile::TempDir, Arc<JobManager>, ConversionRequest) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("book.bin");
    fs::write(&input, b"source").unwrap();
    let request = ConversionRequest {
        family: AssetFamily::Document,
        input_path: input.to_str().unwrap().into(),
        output_root: dir.path().to_str().unwrap().into(),
        output_path: input.to_str().unwrap().into(), // ignored, even with overwrite
        output_format: OutputFormat("bin".into()),
        options: json!({"overwrite":true, "recycle_original":true}),
    };
    let events = JobBroadcaster::new(Box::new(|event| match event {
        CoreJobEvent::ProgressUpdated { id, progress } => json!([id, progress.message]),
        _ => json!(null),
    }));
    (dir, Arc::new(JobManager::new(Arc::new(events))), request)
}

fn submit(manager: &Arc<JobManager>, request: ConversionRequest, count: u32) -> String {
    manager.submit_folder(request, move |_| {
        Ok(Box::new(Pages(count, Box::new(|n| Ok(vec![n as u8])))))
    })
}

async fn finished(manager: &JobManager, id: &str) -> ConversionJob {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let job = manager.get_job(id).unwrap();
            if job.status.is_terminal() {
                assert!(job.reserved_output_path.is_none());
                assert!(job.is_folder());
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

fn untouched(root: &Path) {
    assert_eq!(fs::read(root.join("book.bin")).unwrap(), b"source");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn selection_keeps_source_numbers_and_rejects_duplicate_or_reversed_pages() {
    struct Selected([u32; 2]);
    impl PageProducer for Selected {
        fn page_count(&self) -> u32 {
            2
        }
        fn page_number(&self, index: u32) -> u32 {
            self.0[index as usize - 1]
        }
        fn render(&mut self, index: u32) -> Result<Vec<u8>, AppError> {
            Ok(vec![self.page_number(index) as u8])
        }
    }
    let (dir, manager, mut request) = fixture();
    request.output_format.0 = "png".into();
    for selection in [[0, 5], [2, 2], [5, 2], [2, 5]] {
        let id = manager.submit_folder(request.clone(), move |_| Ok(Box::new(Selected(selection))));
        let job = finished(&manager, &id).await;
        if selection == [2, 5] {
            assert_eq!(job.status, JobStatus::Completed);
            assert_eq!(job.output_paths.len(), 2);
            for (path, n) in job.output_paths.iter().zip(selection) {
                assert!(path.ends_with(&format!("{n:03}.png")));
                assert_eq!(fs::read(path).unwrap(), [n as u8]);
            }
        } else {
            assert_eq!(job.failure.unwrap().stage, JobStage::Validate);
            untouched(dir.path());
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn ordered_folder_is_one_job_and_repeat_gets_a_new_name() {
    let (dir, manager, request) = fixture();
    let (tx, rx) = std::sync::mpsc::channel();
    manager.add_listener(Box::new(move |event| {
        if let Some(message) = event[1].as_str() {
            tx.send(message.to_owned()).unwrap();
        }
        true
    }));
    for (count, name) in [(3, "book"), (200, "book (1)")] {
        let id = submit(&manager, request.clone(), count);
        let job = finished(&manager, &id).await;
        assert_eq!(job.status, JobStatus::Completed, "{:?}", job.failure);
        let folder = dir.path().join(name);
        let result = job.result.unwrap();
        assert_eq!(
            result.output_path.as_deref(),
            Some(job.request.output_path.as_str())
        );
        assert_eq!(
            fs::canonicalize(&job.request.output_path).unwrap(),
            fs::canonicalize(&folder).unwrap()
        );
        assert_eq!(result.output_integrity.unwrap().byte_size, u64::from(count));
        assert_eq!(job.output_paths.len(), count as usize);
        assert_eq!(job.progress.percent, Some(100.0));
        for (n, path) in (1..=count).zip(&job.output_paths) {
            assert!(path.ends_with(&format!("{n:03}.bin")));
            assert_eq!(fs::read(path).unwrap(), [n as u8]);
            assert_eq!(rx.try_recv().unwrap(), format!("Page {n} of {count}"));
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), count as usize);
        manager.cancel_job(&id).unwrap();
        assert_eq!(manager.get_job(&id).unwrap().status, JobStatus::Completed);
    }
    assert_eq!(manager.list_all_jobs().len(), 2);
    assert_eq!(manager.get_queue_summary().completed, 2);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    assert_eq!(fs::read(&request.input_path).unwrap(), b"source");
}

#[tokio::test]
async fn cancel_on_page_50_and_after_last_page_discards_staging() {
    for stop in [50, 200] {
        let (dir, manager, request) = fixture();
        let weak = Arc::downgrade(&manager);
        let message = format!("Page {stop} of 200");
        manager.add_listener(Box::new(move |event| {
            if event[1] == message {
                weak.upgrade()
                    .unwrap()
                    .cancel_job(event[0].as_str().unwrap())
                    .unwrap();
            }
            true
        }));
        let id = submit(&manager, request, 200);
        let job = finished(&manager, &id).await;
        assert_eq!(job.status, JobStatus::Cancelled);
        assert!(job.output_paths.is_empty());
        assert_eq!(job.progress.message, format!("Page {stop} of 200"));
        untouched(dir.path());
    }
}

#[tokio::test]
async fn render_failure_at_100_leaves_no_folder() {
    let (dir, manager, request) = fixture();
    let id = manager.submit_folder(request, |_| {
        Ok(Box::new(Pages(
            200,
            Box::new(|n| {
                if n == 100 {
                    return Err(AppError::Execute("damaged page".into()));
                }
                Ok(vec![1])
            }),
        )))
    });
    let job = finished(&manager, &id).await;
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.failure.unwrap().stage, JobStage::Execute);
    assert_eq!(job.progress.message, "Page 99 of 200");
    assert!(job.output_paths.is_empty());
    untouched(dir.path());
}

#[tokio::test]
async fn concurrent_reservation_and_queued_cancel_preserve_input_and_racing_destination() {
    let (dir, manager, request) = fixture();
    let (ready, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let first = manager.submit_folder(request.clone(), move |_| {
        let mut ready = Some(ready);
        Ok(Box::new(Pages(
            1,
            Box::new(move |_| {
                ready.take().unwrap().send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(15)).unwrap();
                Ok(vec![1])
            }),
        )))
    });
    tokio::time::timeout(Duration::from_secs(15), waiting)
        .await
        .unwrap()
        .unwrap();
    let folder = PathBuf::from(manager.get_job(&first).unwrap().request.output_path);
    let queued = submit(&manager, request.clone(), 3);
    assert_eq!(manager.get_job(&queued).unwrap().status, JobStatus::Queued);
    manager.cancel_job(&queued).unwrap();
    assert_eq!(
        finished(&manager, &queued).await.status,
        JobStatus::Cancelled
    );
    let other = manager.create_job(request.clone());
    assert!(!manager.get_job(&other).unwrap().is_folder());
    for path in [folder.clone(), folder.join("001.bin")] {
        assert_eq!(
            manager
                .try_reserve_output_path(&other, path.to_str().unwrap())
                .unwrap(),
            OutputReservationAttempt::AlreadyReserved
        );
    }
    assert_eq!(
        manager
            .try_reserve_output_path(&other, &request.input_path)
            .unwrap(),
        OutputReservationAttempt::Protected
    );
    manager.update_status(&other, JobStatus::Cancelled).unwrap();
    #[cfg(windows)]
    assert_eq!(
        fs::OpenOptions::new()
            .write(true)
            .open(&request.input_path)
            .unwrap_err()
            .raw_os_error(),
        Some(32)
    );
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("001.bin"), b"owner").unwrap();
    release.send(()).unwrap();
    let job = finished(&manager, &first).await;
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.failure.unwrap().kind, JobFailureKind::Io);
    assert!(job.output_paths.is_empty());
    assert_eq!(fs::read(folder.join("001.bin")).unwrap(), b"owner");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    fs::OpenOptions::new()
        .write(true)
        .open(&request.input_path)
        .unwrap();
}

#[tokio::test]
async fn invalid_selection_extension_and_large_unconfirmed_input_fail_before_staging() {
    let (dir, manager, mut request) = fixture();
    let empty = submit(&manager, request.clone(), 0);
    request.output_format.0 = "../escape".into();
    let invalid = submit(&manager, request.clone(), 1);
    for id in [empty, invalid] {
        let job = finished(&manager, &id).await;
        assert_eq!(job.failure.unwrap().stage, JobStage::Validate);
        untouched(dir.path());
    }
    request.output_format.0 = "bin".into();
    fs::OpenOptions::new()
        .write(true)
        .open(&request.input_path)
        .unwrap()
        .set_len(LARGE_INPUT_BYTES + 1)
        .unwrap();
    let id = manager.submit_folder(request, |_| panic!("must not open"));
    let failure = finished(&manager, &id).await.failure.unwrap();
    assert_eq!(failure.kind, JobFailureKind::Validation);
    assert!(failure.message.contains("confirm"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
