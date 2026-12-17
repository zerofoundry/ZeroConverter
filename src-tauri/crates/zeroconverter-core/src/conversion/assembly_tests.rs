// Queue-level tests using a deterministic producer.
use super::*;
use crate::conversion::types::{AssetFamily, OutputFormat};
use crate::jobs::{ConversionJob, CoreJobEvent, JobBroadcaster, JobFailureKind};
use serde_json::json;
use std::fs;
use std::time::Duration;

fn fixture() -> (
    tempfile::TempDir,
    Arc<JobManager>,
    ConversionRequest,
    Vec<PathBuf>,
) {
    let dir = tempfile::tempdir().unwrap();
    let inputs: Vec<_> = ["book.pdf", "z.pdf", "a.pdf"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let path = dir.path().join(name);
            fs::write(&path, [i as u8]).unwrap();
            path
        })
        .collect();
    let request = ConversionRequest {
        family: AssetFamily::Document,
        input_path: inputs[0].to_str().unwrap().into(),
        output_root: dir.path().to_str().unwrap().into(),
        output_path: inputs[1].to_str().unwrap().into(),
        output_format: OutputFormat("pdf".into()),
        options: json!({"recycle_original":true,"overwrite":true,"assembly":true}),
    };
    let events = JobBroadcaster::new(Box::new(|event| match event {
        CoreJobEvent::ProgressUpdated { id, progress } => json!([id, progress.message]),
        _ => json!(null),
    }));
    (
        dir,
        Arc::new(JobManager::new(Arc::new(events))),
        request,
        inputs,
    )
}

fn assert_originals(inputs: &[PathBuf]) {
    for (index, input) in inputs.iter().enumerate() {
        assert_eq!(fs::read(input).unwrap(), [index as u8]);
        fs::OpenOptions::new().write(true).open(input).unwrap();
    }
}

async fn finished(manager: &JobManager, id: &str, status: JobStatus) -> ConversionJob {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let job = manager.get_job(id).unwrap();
            if job.status.is_terminal() {
                assert!(job.is_assembly() && !job.is_folder());
                assert_eq!(job.status, status, "{:?}", job.failure);
                assert!(job.reserved_output_path.is_none());
                assert!(!job.request.recycle_original() && !job.request.overwrite());
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn ordered_inputs_share_one_result_and_all_are_protected() {
    let (dir, manager, request, inputs) = fixture();
    let existing = dir.path().join("book (1).pdf");
    fs::write(&existing, b"owner").unwrap();
    let ordered = vec![
        inputs[0].clone(),
        inputs[1].clone(),
        inputs[2].clone(),
        inputs[1].clone(),
    ];
    let id = manager.submit_assembly(request.clone(), ordered.clone(), |paths, ctx| {
        let mut bytes = Vec::new();
        for path in paths {
            #[cfg(windows)]
            assert_eq!(
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .unwrap_err()
                    .raw_os_error(),
                Some(32)
            );
            bytes.extend(fs::read(path).unwrap());
            ctx.report(100.0 * bytes.len() as f32 / paths.len() as f32, "Reading");
        }
        Ok(bytes)
    });
    // The current-thread runtime has not yet started the worker.
    let mut other = request;
    other.input_path = inputs[2].to_str().unwrap().into();
    let reader = manager.create_job(other);
    assert!(!manager.get_job(&reader).unwrap().is_assembly());
    assert!(manager.take_recyclable_input(&reader).is_none());
    for input in &inputs {
        assert_eq!(
            manager
                .try_reserve_output_path(&reader, input.to_str().unwrap())
                .unwrap(),
            OutputReservationAttempt::Protected
        );
    }
    manager
        .update_status(&reader, JobStatus::Cancelled)
        .unwrap();
    let job = finished(&manager, &id, JobStatus::Completed).await;
    assert!(job.inputs().eq(ordered.iter().map(PathBuf::as_path)));
    assert_eq!(job.progress.percent, Some(100.0));
    let result = job.result.unwrap();
    assert_eq!(result.input_integrity.unwrap().byte_size, 4);
    assert_eq!(result.output_integrity.unwrap().byte_size, 4);
    let path = result.output_path.unwrap();
    assert!(path.ends_with("book (2).pdf"));
    assert_eq!(fs::read(path).unwrap(), [0, 1, 2, 1]);
    assert_eq!(fs::read(existing).unwrap(), b"owner");
    assert_originals(&inputs);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
    manager.cancel_job(&id).unwrap();
    assert_eq!(manager.get_job(&id).unwrap().status, JobStatus::Completed);
}

#[tokio::test]
async fn single_txt_and_200_input_pdf_get_separate_new_names() {
    let (dir, manager, mut request, inputs) = fixture();
    request.output_format.0 = "txt".into();
    let id = manager.submit_assembly(request.clone(), vec![inputs[0].clone()], |_, _| {
        Ok(b"text".to_vec())
    });
    finished(&manager, &id, JobStatus::Completed).await;
    assert_eq!(fs::read(dir.path().join("book.txt")).unwrap(), b"text");
    request.output_format.0 = "pdf".into();
    let id = manager.submit_assembly(request, vec![inputs[0].clone(); MAX_INPUTS], |paths, _| {
        Ok(vec![1; paths.len()])
    });
    finished(&manager, &id, JobStatus::Completed).await;
    assert_eq!(
        fs::read(dir.path().join("book (1).pdf")).unwrap(),
        vec![1; MAX_INPUTS]
    );
    assert_originals(&inputs);
}

#[tokio::test]
async fn reject_invalid_or_missing_inputs_and_unsupported_extension_before_production() {
    let (dir, manager, mut request, inputs) = fixture();
    for paths in [
        vec![],
        vec![inputs[1].clone()],
        vec![inputs[0].clone(); MAX_INPUTS + 1],
        vec![inputs[0].clone(), dir.path().join("missing.pdf")],
        inputs.clone(),
    ] {
        if paths == inputs {
            request.output_format.0 = "exe".into();
        }
        let id = manager.submit_assembly(request.clone(), paths, |_, _| {
            panic!("invalid input reached producer")
        });
        let job = finished(&manager, &id, JobStatus::Failed).await;
        assert_eq!(job.failure.unwrap().stage, JobStage::Validate);
        assert_originals(&inputs);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}

#[tokio::test]
#[cfg(windows)]
async fn busy_secondary_aborts_instead_of_reading_an_unguarded_input() {
    let (dir, manager, request, inputs) = fixture();
    let writer = fs::OpenOptions::new().write(true).open(&inputs[2]).unwrap();
    let id = manager.submit_assembly(request, inputs.clone(), |_, _| {
        panic!("an input was not protected")
    });
    drop(writer);
    let job = finished(&manager, &id, JobStatus::Failed).await;
    assert_eq!(job.failure.unwrap().kind, JobFailureKind::Io);
    assert_originals(&inputs);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[tokio::test]
async fn consent_uses_the_total_input_size() {
    let (dir, manager, mut request, inputs) = fixture();
    fs::OpenOptions::new()
        .write(true)
        .open(&inputs[2])
        .unwrap()
        .set_len(LARGE_INPUT_BYTES - 1)
        .unwrap();
    let id = manager.submit_assembly(request.clone(), inputs.clone(), |_, _| {
        panic!("consent was missing")
    });
    let job = finished(&manager, &id, JobStatus::Failed).await;
    assert!(job.failure.unwrap().message.contains("confirm"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    request.options["confirm_large"] = json!(true);
    let id = manager.submit_assembly(request, inputs, |_, _| Ok(vec![1]));
    let job = finished(&manager, &id, JobStatus::Completed).await;
    assert_eq!(
        job.result.unwrap().input_integrity.unwrap().byte_size,
        LARGE_INPUT_BYTES + 1
    );
}

#[tokio::test]
async fn queued_mid_producer_and_staged_cancel_drop_outputs_and_release_inputs() {
    for when in ["queued", "middle", "Prepared output"] {
        let (dir, manager, request, inputs) = fixture();
        let weak = Arc::downgrade(&manager);
        manager.add_listener(Box::new(move |event| {
            if event[1] == when {
                weak.upgrade()
                    .unwrap()
                    .cancel_job(event[0].as_str().unwrap())
                    .unwrap();
            }
            true
        }));
        let id = manager.submit_assembly(request, inputs.clone(), move |_, ctx| {
            ctx.report(50.0, "middle");
            assert_eq!(ctx.is_cancelled(), when == "middle");
            Ok(vec![1])
        });
        if when == "queued" {
            manager.cancel_job(&id).unwrap();
        }
        let job = finished(&manager, &id, JobStatus::Cancelled).await;
        if when != "queued" {
            assert_eq!(job.progress.message, when);
        }
        assert_originals(&inputs);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}

#[tokio::test]
async fn no_output_on_error_or_empty_bytes_and_no_replacement_at_move() {
    let (dir, manager, request, inputs) = fixture();
    for outcome in [Err(AppError::Execute("damaged".into())), Ok(Vec::new())] {
        let id = manager.submit_assembly(request.clone(), inputs.clone(), move |_, _| outcome);
        let job = finished(&manager, &id, JobStatus::Failed).await;
        assert_eq!(job.failure.unwrap().stage, JobStage::Execute);
        assert_originals(&inputs);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
    let target = dir.path().join("book (1).pdf");
    let other = target.clone();
    let id = manager.submit_assembly(request, inputs.clone(), move |_, _| {
        fs::write(other, b"other").unwrap();
        Ok(vec![1])
    });
    let job = finished(&manager, &id, JobStatus::Failed).await;
    assert_eq!(job.failure.unwrap().kind, JobFailureKind::Io);
    assert_eq!(fs::read(target).unwrap(), b"other");
    assert_originals(&inputs);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
}
