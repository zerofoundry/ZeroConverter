use super::*;
#[test]
fn selections_are_ordered_and_bounded() {
    assert_eq!(selection(&[], 3).unwrap(), [1, 2, 3]);
    assert_eq!(selection(&[2, 5], 5).unwrap(), [2, 5]);
    for invalid in [&[0][..], &[5, 2], &[1, 1], &[6]] {
        assert!(selection(invalid, 5).is_err());
    }
}

#[test]
fn invalid_requests_never_enter_pdfium() {
    let missing = Path::new("unused.pdf");
    for (dpi, format) in [(0, "png"), (601, "jpg"), (144, "pdf"), (144, "bin")] {
        assert!(matches!(
            producer(missing, &[], dpi, format),
            Err(AppError::Validate(_))
        ));
    }
    assert!(matches!(
        text(missing, &[], &|| true),
        Err(AppError::Cancelled)
    ));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("broken.pdf");
    for bytes in [b"not a PDF\n%%EOF".as_slice(), b"%PDF-1.7\ntruncated"] {
        std::fs::write(&file, bytes).unwrap();
        assert!(matches!(read_input(&file), Err(AppError::Probe(_))));
    }
}

#[test]
fn bytes_behind_the_end_marker_are_accepted_but_a_cut_file_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mailed.pdf");
    let whole = fixture();
    for tail in [
        &b""[..],
        b"\r\n\0\0\0\0",
        b"\n<!-- scanned by gateway -->\n",
    ] {
        std::fs::write(&file, [whole.as_slice(), tail].concat()).unwrap();
        assert!(read_input(&file).is_ok());
    }
    let mut far = whole.clone();
    far.resize(whole.len() + 2048, b'x');
    for bytes in [&whole[..whole.len() - 6], &far] {
        std::fs::write(&file, bytes).unwrap();
        assert!(matches!(read_input(&file), Err(AppError::Probe(_))));
    }
}

fn fixture() -> Vec<u8> {
    use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str};
    let mut pdf = Pdf::new();
    let tree = Ref::new(2);
    let font = Ref::new(3);
    let ids = [Ref::new(4), Ref::new(5), Ref::new(6)];
    pdf.catalog(Ref::new(1)).pages(tree);
    pdf.pages(tree).kids(ids).count(3);
    pdf.type1_font(font).base_font(Name(b"Helvetica"));
    for (i, label) in ["First page", "", "Last page"].iter().enumerate() {
        let stream = Ref::new(7 + i as i32);
        let mut page = pdf.page(ids[i]);
        page.parent(tree)
            .media_box(Rect::new(0., 0., 120., 72.))
            .contents(stream);
        page.resources().fonts().pair(Name(b"F1"), font);
        page.finish();
        let mut content = Content::new();
        content
            .set_fill_rgb(1., 0., 0.)
            .rect(4., 4., 20., 20.)
            .fill_nonzero();
        if !label.is_empty() {
            content
                .begin_text()
                .set_font(Name(b"F1"), 12.)
                .next_line(10., 50.)
                .show(Str(label.as_bytes()))
                .end_text();
        }
        pdf.stream(stream, &content.finish());
    }
    pdf.finish()
}

#[test]
#[ignore = "requires the pinned PDFium runtime"]
fn native_pages_and_text() {
    use image::ImageFormat;
    assert!(available());
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("book.pdf");
    let original = fixture();
    std::fs::write(&input, &original).unwrap();
    assert_eq!(page_count(&input).unwrap(), 3);
    for (format, kind) in [
        ("png", ImageFormat::Png),
        ("jpg", ImageFormat::Jpeg),
        ("webp", ImageFormat::WebP),
    ] {
        let mut pages = producer(&input, &[1, 3], 144, format).unwrap();
        assert_eq!(pages.page_count(), 2);
        assert!(matches!(page_count(&input), Err(AppError::Execute(_))));
        assert_eq!(pages.page_number(2), 3);
        assert!(pages.render(0).is_err());
        assert!(pages.render(3).is_err());
        let encoded = pages.render(2).unwrap();
        assert_eq!(image::guess_format(&encoded).unwrap(), kind);
        let image = image::load_from_memory(&encoded).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (240, 144));
        let [r, g, b] = image[(24, 120)].0;
        assert!(r > 240 && g < 15 && b < 15);
        assert!(image[(220, 8)].0.iter().all(|&ch| ch > 240));
    }
    let words = String::from_utf8(text(&input, &[1, 3], &|| false).unwrap()).unwrap();
    assert_eq!(words, "First page\n\x0c\nLast page");
    assert!(
        matches!(text(&input,&[2],&||false),Err(AppError::Execute(e)) if e.contains("No text layer"))
    );
    let calls = std::cell::Cell::new(0);
    assert!(matches!(
        text(&input, &[], &|| {
            calls.set(calls.get() + 1);
            calls.get() > 2
        }),
        Err(AppError::Cancelled)
    ));
    assert_eq!(std::fs::read(&input).unwrap(), original);
    std::fs::write(&input, b"%PDF-1.7\nnot an object\n%%EOF").unwrap();
    assert!(matches!(page_count(&input), Err(AppError::Probe(_))));
}

#[test]
#[ignore = "requires pinned PDFium and ZC_PDF_FIXTURES synthetic probe directory"]
fn native_b1_documents() {
    let dir = std::path::PathBuf::from(std::env::var_os("ZC_PDF_FIXTURES").unwrap());
    let book = dir.join("mixed3.pdf");
    let first = String::from_utf8(text(&book, &[1], &|| false).unwrap()).unwrap();
    assert!(
        first.contains("İstanbul") && first.contains("Şişli"),
        "{first}"
    );
    assert!(
        matches!(text(&book,&[3],&||false),Err(AppError::Execute(e)) if e.contains("No text layer"))
    );
    assert!(matches!(
        page_count(&dir.join("cut.pdf")),
        Err(AppError::Probe(_))
    ));
    assert!(
        matches!(page_count(&dir.join("locked.pdf")),Err(AppError::Validate(e)) if e.contains("password"))
    );
    assert!(matches!(
        producer(&dir.join("large.pdf"), &[], 144, "png")
            .unwrap()
            .render(1),
        Err(AppError::Validate(_))
    ));
    let large = dir.join("mixed200.pdf");
    assert_eq!(page_count(&large).unwrap(), 200);
    let mut pages = producer(&large, &[2, 5], 144, "png").unwrap();
    for (index, number) in [(1, 2), (2, 5)] {
        assert_eq!(pages.page_number(index), number);
        let image = image::load_from_memory(&pages.render(index).unwrap())
            .unwrap()
            .into_rgb8();
        let baseline = image::open(dir.join(format!("pdfium-mixed200/{number:03}.png")))
            .unwrap()
            .into_rgb8();
        assert!(
            image == baseline,
            "Source page {number} differs from the reference."
        );
    }
}
