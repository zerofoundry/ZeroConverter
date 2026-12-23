use super::*;
use crate::jobs::{ConversionJob, JobBroadcaster, JobStatus};
use std::{fs, time::Duration};

fn manager() -> Arc<JobManager> {
    Arc::new(JobManager::new(Arc::new(JobBroadcaster::new(Box::new(
        |_| serde_json::Value::Null,
    )))))
}

fn request(action: Action, inputs: &[PathBuf], pages: &str) -> Request {
    Request {
        action,
        inputs: inputs.to_vec(),
        folder: None,
        pages: pages.into(),
        format: (action == Action::Render).then(|| "png".into()),
        dpi: Some(72),
        confirm_large: false,
    }
}

async fn complete(manager: &Arc<JobManager>, request: Request) -> ConversionJob {
    let id = submit(manager, request).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let job = manager.get_job(&id).unwrap();
            if job.status.is_terminal() {
                assert_eq!(job.status, JobStatus::Completed, "{:?}", job.failure);
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

async fn book(dir: &Path, m: &Arc<JobManager>) -> PathBuf {
    let files = [dir.join("z.png"), dir.join("a.png")];
    for (path, color) in files.iter().zip([[250u8, 0, 0], [0, 0, 250]]) {
        ::image::RgbImage::from_pixel(24, 24, ::image::Rgb(color))
            .save(path)
            .unwrap();
    }
    let existing = dir.join("z.pdf");
    fs::write(&existing, b"original").unwrap();
    let job = complete(m, request(Action::Images, &files, "")).await;
    assert_eq!(fs::read(existing).unwrap(), b"original");
    assert!(files.iter().all(|p| p.is_file()));
    let path = PathBuf::from(job.result.unwrap().output_path.unwrap());
    assert!(fs::read(&path).unwrap().starts_with(b"%PDF-"));
    path
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn a_pdf_over_the_reader_limit_is_refused_before_any_question() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.pdf");
    let file = fs::File::create(&path).unwrap();
    file.set_len(crate::pdf::reader::MAX_INPUT_BYTES + 1)
        .unwrap();
    let error = inspect(&[path], true).err().unwrap().to_string();
    assert!(error.contains("256 MiB"), "{error}");
}

#[tokio::test]
async fn images_do_not_require_reader_or_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager();
    let file = book(dir.path(), &m).await;
    let valid = request(Action::Images, &[dir.path().join("z.png")], "");
    assert!(matches!(
        submit_checked(&m, valid, || Err(AppError::Cancelled)),
        Err(AppError::Cancelled)
    ));
    let invalid = request(Action::Images, std::slice::from_ref(&file), "1");
    assert!(submit_checked(&m, invalid, || panic!(
        "invalid requests must not consume a selection"
    ))
    .is_err());
    assert!(submit(&m, request(Action::Images, &[file], "1")).is_err());
    assert!(submit(&m, request(Action::Images, &[], "")).is_err());
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[tokio::test]
#[ignore = "requires pinned PDFium and ZC_PDF_FIXTURES"]
async fn native_pdf_queue_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager();
    let book = book(dir.path(), &m).await;
    let single = std::slice::from_ref(&book);
    assert_eq!(inspect(single, true).unwrap().page_count, Some(2));
    assert!(submit(&m, request(Action::Merge, single, "")).is_err());
    assert!(submit(&m, request(Action::Extract, single, "")).is_err());
    let out = complete(&m, request(Action::Extract, single, "2")).await;
    let extracted = PathBuf::from(out.request.output_path);
    let merged = complete(&m, request(Action::Merge, &[extracted, book], "")).await;
    let combined = PathBuf::from(merged.request.output_path);
    assert_eq!(
        inspect(std::slice::from_ref(&combined), true)
            .unwrap()
            .page_count,
        Some(3)
    );
    let rendered = complete(&m, request(Action::Render, &[combined], "1-2")).await;
    assert_eq!(rendered.output_paths.len(), 2);
    for (path, channel) in rendered.output_paths.iter().zip([2, 0]) {
        let img = ::image::open(path).unwrap().to_rgb8();
        let pixel = img.get_pixel(img.width() / 2, img.height() / 2);
        assert!(pixel[channel] > 220 && pixel[2 - channel] < 20, "{pixel:?}");
    }
    let source = dir.path().join("sample.pdf");
    let fixture = PathBuf::from(std::env::var_os("ZC_PDF_FIXTURES").unwrap()).join("mixed3.pdf");
    fs::copy(fixture, &source).unwrap();
    let text = complete(&m, request(Action::Text, std::slice::from_ref(&source), "")).await;
    assert!(!fs::read_to_string(text.request.output_path)
        .unwrap()
        .trim()
        .is_empty());
    let mut padded = fs::read(&source).unwrap();
    padded.resize(padded.len() + 65536, b' ');
    fs::write(&source, &padded).unwrap();
    let out = complete(
        &m,
        request(Action::Compact, std::slice::from_ref(&source), ""),
    )
    .await;
    assert!(fs::metadata(out.request.output_path).unwrap().len() < padded.len() as u64);
    assert_eq!(fs::read(source).unwrap(), padded);
}
