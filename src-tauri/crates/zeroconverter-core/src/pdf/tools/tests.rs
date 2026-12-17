use super::*;
use std::{fs, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

#[test]
fn invalid_combinations_and_cancellation_need_no_runtime() {
    let files = [PathBuf::from("a.pdf"), PathBuf::from("b.pdf")];
    for (inputs, pages, compact) in [
        (&files[..0], &[][..], false),
        (&files[..], &[1], false),
        (&files[..], &[], true),
        (&files[..1], &[1], true),
    ] {
        assert!(matches!(
            assemble(inputs, pages, compact, &ExecContext::none()),
            Err(AppError::Validate(_))
        ));
    }
    let token = CancellationToken::new();
    token.cancel();
    let ctx = ExecContext {
        token: Some(token),
        progress: None,
    };
    assert!(matches!(
        assemble(&files, &[], false, &ctx),
        Err(AppError::Cancelled)
    ));
}

fn send(writer: &mut Writer<'_>, bytes: &[u8]) -> i32 {
    // SAFETY: both the writer and the supplied bytes live through the call.
    unsafe {
        (writer.base.write_block)(
            ptr::from_mut(writer).cast(),
            bytes.as_ptr().cast(),
            bytes.len() as u32,
        )
    }
}

#[test]
fn callback_stops_on_overflow_or_cancellation() {
    let token = CancellationToken::new();
    let ctx = ExecContext {
        token: Some(token.clone()),
        progress: None,
    };
    let mut writer = Writer::new(&ctx, 4);
    assert_eq!(send(&mut writer, b"abc"), 1);
    assert_eq!(send(&mut writer, b"de"), 0);
    assert_eq!(send(&mut writer, b"d"), 0);
    assert!(matches!(writer.failure, Some(Failure::Limit)));
    assert_eq!(writer.bytes, b"abc");

    let mut writer = Writer::new(&ctx, 4);
    assert_eq!(send(&mut writer, b"abcd"), 1);
    token.cancel();
    assert_eq!(send(&mut writer, b""), 0);
    assert_eq!(writer.bytes, b"abcd");
}

#[test]
#[ignore = "requires the pinned PDFium runtime"]
fn compact_keeps_searchable_text_and_rejects_a_non_smaller_copy() {
    use pdf_writer::{Finish, Name, Pdf, Rect, Ref};
    let mut pdf = Pdf::new();
    let tree = Ref::new(2);
    let page = Ref::new(3);
    let font = Ref::new(4);
    let content = Ref::new(5);
    pdf.catalog(Ref::new(1)).pages(tree);
    pdf.pages(tree).kids([page]).count(1);
    pdf.type1_font(font).base_font(Name(b"Helvetica"));
    let mut p = pdf.page(page);
    p.parent(tree)
        .media_box(Rect::new(0., 0., 200., 100.))
        .contents(content);
    p.resources().fonts().pair(Name(b"F1"), font);
    p.finish();
    let mut stream = b"BT /F1 12 Tf 10 50 Td (Keep this text) Tj ET".to_vec();
    stream.resize(8192, b' ');
    pdf.stream(content, &stream);
    let original = pdf.finish();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("original.pdf");
    let output = dir.path().join("compact.pdf");
    fs::write(&source, &original).unwrap();
    let compact = |path| assemble(std::slice::from_ref(path), &[], true, &ExecContext::none());
    let bytes = compact(&source).unwrap();
    assert!(bytes.len() < original.len());
    fs::write(&output, &bytes).unwrap();
    assert_eq!(
        reader::text(&output, &[], &|| false).unwrap(),
        b"Keep this text"
    );
    assert!(matches!(compact(&output), Err(AppError::Validate(msg)) if msg.contains("smaller")));
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(fs::read(output).unwrap(), bytes);
}

#[test]
#[ignore = "requires the pinned PDFium runtime and ZC_PDF_FIXTURES synthetic probe directory"]
fn merge_and_extract_preserve_page_order_text_and_scans() {
    let root = PathBuf::from(std::env::var_os("ZC_PDF_FIXTURES").unwrap());
    let book = root.join("mixed3.pdf");
    let original = fs::read(&book).unwrap();
    let inputs = std::slice::from_ref(&book);
    let ctx = ExecContext::none();
    for bad in [&[0][..], &[2, 1], &[2, 2], &[4]] {
        assert!(matches!(
            assemble(inputs, bad, false, &ctx),
            Err(AppError::Validate(_))
        ));
    }
    for (file, code) in [
        ("cut.pdf", "unsupported_input"),
        ("locked.pdf", "invalid_request"),
    ] {
        let err = assemble(&[book.clone(), root.join(file)], &[], false, &ctx).unwrap_err();
        assert_eq!(err.code(), code);
    }
    let dir = tempfile::tempdir().unwrap();
    let subset = dir.path().join("subset.pdf");
    fs::write(&subset, assemble(inputs, &[1, 3], false, &ctx).unwrap()).unwrap();
    assert_eq!(reader::page_count(&subset).unwrap(), 2);
    let merged = dir.path().join("merged.pdf");
    let sources = [subset, book.clone()];
    fs::write(&merged, assemble(&sources, &[], false, &ctx).unwrap()).unwrap();
    assert_eq!(reader::page_count(&merged).unwrap(), 5);
    let text = |file: &Path, pages: &[u32]| reader::text(file, pages, &|| false).unwrap();
    assert_eq!(text(&merged, &[1]), text(&book, &[1]));
    assert_eq!(text(&merged, &[3, 4, 5]), text(&book, &[]));
    let render = |file: &Path, page| {
        reader::producer(file, &[page], 72, "png")
            .unwrap()
            .render(1)
            .unwrap()
    };
    assert!(render(&merged, 2) == render(&book, 3), "scan changed");
    assert!(
        render(&merged, 4) == render(&book, 2),
        "rotated page changed"
    );

    let token = CancellationToken::new();
    let ctx = ExecContext {
        token: Some(token.clone()),
        progress: Some(Arc::new(move |percent, _| {
            if percent > 1.0 {
                token.cancel();
            }
        })),
    };
    assert!(matches!(
        assemble(&sources, &[], false, &ctx),
        Err(AppError::Cancelled)
    ));
    assert_eq!(fs::read(book).unwrap(), original);
}
