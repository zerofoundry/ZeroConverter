//! The single-image route and ordered jobs use the same page writer. Only the
//! caller owns the input guards and the final atomic write.
use super::options::{compute_resize_target, ImageOptions};
use crate::app_error::AppError;
use crate::conversion::grouped::MAX_INPUTS as MAX_PAGES;
use crate::conversion::traits::ExecContext;
use crate::handlers::image::formats::raster::swaps_axes;
use image::metadata::Orientation;
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use std::path::{Path, PathBuf};

// The writer returns the whole encoded document. This bounds its byte length,
// not allocator capacity or the transient buffers for the current raster.
const MAX_PDF_BYTES: usize = 512 * 1024 * 1024;

fn check_count(count: usize) -> Result<(), AppError> {
    if !(1..=MAX_PAGES).contains(&count) {
        return Err(AppError::Validate(format!(
            "Choose 1 to {MAX_PAGES} images for one PDF."
        )));
    }
    Ok(())
}

fn check_input(path: &Path) -> Result<String, AppError> {
    let format = super::probe::probe_image(path)?.0;
    if !super::route_allowed(&format, "pdf")
        || !super::formats::find(&format).is_some_and(|m| m.descriptor.can_read)
    {
        return Err(AppError::Validate(
            "PDF pages require readable raster images.".into(),
        ));
    }
    crate::image_limits::validate_image_dimensions(path)?;
    super::validate::validate_static(path, &format)?;
    Ok(format)
}

/// Preflight without creating a document or writing files. Full image decoding
/// can still fail, so the writer also checks each input as it consumes it.
pub fn validate_pdf_inputs(inputs: &[PathBuf]) -> Result<(), AppError> {
    check_count(inputs.len())?;
    for input in inputs {
        check_input(input)?;
    }
    Ok(())
}

/// Compose one page per path, in exactly the order supplied by the caller.
pub fn images_to_pdf(inputs: &[PathBuf], ctx: &ExecContext) -> Result<Vec<u8>, AppError> {
    document(inputs, &ImageOptions::default(), ctx, MAX_PDF_BYTES)
}

pub(super) fn single_page(
    input: &Path,
    options: &ImageOptions,
    ctx: &ExecContext,
) -> Result<Vec<u8>, AppError> {
    document(&[input], options, ctx, MAX_PDF_BYTES)
}

fn too_large() -> AppError {
    AppError::Validate(
        "The PDF exceeds the 512 MiB output budget. Choose fewer or smaller images.".into(),
    )
}

fn document(
    inputs: &[impl AsRef<Path>],
    options: &ImageOptions,
    ctx: &ExecContext,
    limit: usize,
) -> Result<Vec<u8>, AppError> {
    ctx.check_cancelled()?;
    check_count(inputs.len())?;
    // Bounded above by MAX_PAGES. Object 1 is the catalog, 2 the page tree,
    // followed by three unique objects per page: page, image, content.
    let count = inputs.len() as i32;
    let pages = Ref::new(2);
    let page_id = |i| Ref::new(3 + 3 * i);
    let mut pdf = Pdf::new();
    pdf.catalog(Ref::new(1)).pages(pages);
    pdf.pages(pages).kids((0..count).map(page_id)).count(count);
    // Reserve 20 bytes per xref entry, plus room for the trailer and each
    // page's fixed dictionaries and drawing commands. No input strings are
    // written into those dictionaries.
    let overhead = 1024 + (3 + inputs.len() * 3) * 20 + inputs.len() * 2048;
    let mut remaining = limit
        .checked_sub(pdf.len() + overhead)
        .ok_or_else(too_large)?;
    for (i, path) in inputs.iter().enumerate() {
        ctx.check_cancelled()?;
        let id = page_id(i as i32);
        let written = append_page(&mut pdf, id, path.as_ref(), options, ctx, remaining)?;
        remaining -= written;
        ctx.report(
            100.0 * (i + 1) as f32 / count as f32,
            &format!("Page {}/{}", i + 1, count),
        );
        ctx.check_cancelled()?;
    }
    let bytes = pdf.finish();
    if bytes.len() > limit {
        return Err(too_large());
    }
    ctx.check_cancelled()?;
    Ok(bytes)
}

/// Alpha-composite an RGBA image over a solid white background, returning raw RGB bytes.
/// This is an explicit helper to prevent transparent regions from becoming black in PDF.
fn flatten_rgba_to_rgb_over_white(rgba: &image::RgbaImage) -> Vec<u8> {
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        let alpha = a as f32 / 255.0;
        let inv = 1.0 - alpha;
        // Composite over white (255, 255, 255)
        rgb.push((r as f32 * alpha + 255.0 * inv).round() as u8);
        rgb.push((g as f32 * alpha + 255.0 * inv).round() as u8);
        rgb.push((b as f32 * alpha + 255.0 * inv).round() as u8);
    }
    rgb
}

/// Room for EXIF, ICC and XMP on top of raw pixel size. A JPEG bigger than its
/// own uncompressed pixels plus this is not embedded as is: it is decoded and
/// re-encoded instead, so the read stays bounded by the pixel budget.
const JPEG_EMBED_EXTRA_BYTES: u64 = 4 * 1024 * 1024;

/// The JPEG's own bytes with its size and whether it is gray, when they can
/// go into the PDF as they are (`/DCTDecode`): an 8-bit Huffman-coded gray
/// or RGB frame, not resized, within the pixel budget, and not much bigger
/// than its pixels. Anything else (CMYK, 12-bit, or a header this check does
/// not follow) is `None`, and the caller decodes the file and writes it
/// anew: an odd header never refuses a file that converts.
fn jpeg_to_embed(input_path: &Path, options: &ImageOptions) -> Option<PageImage> {
    use super::formats::raster::read_jpeg_header;
    use image::ImageDecoder;
    use std::io::{Cursor, Read};

    let file = std::fs::File::open(input_path).ok()?;
    let header = read_jpeg_header(&mut std::io::BufReader::new(file)).ok()?;
    let (w, h) = (header.width, header.height);
    if !header.embeddable_in_pdf()
        || compute_resize_target(w, h, options).is_some()
        || crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(w, h))
            .is_err()
    {
        return None;
    }
    let grayscale = header.components == 1;
    let cap = u64::from(w) * u64::from(h) * u64::from(header.components) + JPEG_EMBED_EXTRA_BYTES;
    if std::fs::metadata(input_path).ok()?.len() > cap {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(input_path)
        .and_then(|f| f.take(cap + 1).read_to_end(&mut bytes))
        .ok()?;
    // The bytes that go into the PDF must be the JPEG that was checked: same
    // header, not grown since.
    if bytes.len() as u64 > cap || read_jpeg_header(&mut Cursor::new(&bytes)).ok()? != header {
        return None;
    }
    // The decoder must agree on size and colour.
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&bytes)).ok()?;
    let color = if grayscale {
        image::ColorType::L8
    } else {
        image::ColorType::Rgb8
    };
    if decoder.dimensions() != (w, h) || decoder.color_type() != color {
        return None;
    }
    let orientation = super::formats::raster::orientation(&mut decoder);
    // A good header is not a good picture: the pixels must decode too (a
    // JPEG without its quantization tables reads fine up to here). One that
    // does not goes the decode path, which reports why.
    let mut pixels = vec![0u8; usize::try_from(decoder.total_bytes()).ok()?];
    decoder.read_image(&mut pixels).ok()?;
    Some(PageImage {
        width: w,
        height: h,
        data: bytes,
        filter: Filter::DctDecode,
        grayscale,
        orientation,
    })
}

/// One page's picture as it is stored, and how to turn it upright.
struct PageImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
    filter: Filter,
    grayscale: bool,
    orientation: Orientation,
}

/// PDF readers ignore EXIF, so the page draws the stored picture turned: the
/// matrix that puts the unit square, as `orientation` shows it, on a page of
/// `w` x `h` points.
fn placement(orientation: Orientation, w: f32, h: f32) -> [f32; 6] {
    match orientation {
        Orientation::NoTransforms => [w, 0.0, 0.0, h, 0.0, 0.0],
        Orientation::Rotate90 => [0.0, -h, w, 0.0, 0.0, h],
        Orientation::Rotate180 => [-w, 0.0, 0.0, -h, w, h],
        Orientation::Rotate270 => [0.0, h, -w, 0.0, w, 0.0],
        Orientation::FlipHorizontal => [-w, 0.0, 0.0, h, w, 0.0],
        Orientation::FlipVertical => [w, 0.0, 0.0, -h, 0.0, h],
        Orientation::Rotate90FlipH => [0.0, -h, -w, 0.0, w, h],
        Orientation::Rotate270FlipH => [0.0, h, w, 0.0, 0.0, 0.0],
    }
}

/// A phone photo stored without loss is ten times its file size, and a few
/// dozen would fill the document. These formats are lossy already, so their
/// pages are stored as high-quality JPEG.
const PDF_JPEG_QUALITY: u8 = 92;

fn encode_page_jpeg(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, PDF_JPEG_QUALITY)
        .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| AppError::Execute(format!("Failed to encode the page: {e}")))?;
    Ok(out)
}

// Stop during compression if this page would exhaust the remaining document
// budget. No additional compressed pages are retained alongside the writer.
fn compress_rgb(rgb: &[u8], remaining: usize, ctx: &ExecContext) -> Result<Vec<u8>, AppError> {
    use miniz_oxide::deflate::core::{
        compress_to_output, create_comp_flags_from_zip_params, CompressorOxide, TDEFLFlush,
        TDEFLStatus,
    };
    let mut compressor = CompressorOxide::new(create_comp_flags_from_zip_params(6, 15, 0));
    let mut compressed = Vec::new();
    let (status, read) = compress_to_output(&mut compressor, rgb, TDEFLFlush::Finish, |chunk| {
        if ctx.is_cancelled() || chunk.len() > remaining - compressed.len() {
            return false;
        }
        compressed.extend_from_slice(chunk);
        true
    });
    ctx.check_cancelled()?;
    if status != TDEFLStatus::Done || read != rgb.len() {
        return Err(too_large());
    }
    Ok(compressed)
}

/// The largest page side PDF readers accept without /UserUnit: 200 inches.
const MAX_PAGE_POINTS: f32 = 14_400.0;

fn page_size(width: u32, height: u32) -> (f32, f32) {
    let (w, h) = (width as f32, height as f32);
    let scale = (MAX_PAGE_POINTS / w.max(h)).min(1.0);
    (w * scale, h * scale)
}

/// One oriented image pixel is one PDF point, up to the 200-inch page that
/// readers accept: a larger picture keeps every pixel on a page scaled down
/// to fit. The image data is dropped before another page is decoded.
fn append_page(
    pdf: &mut Pdf,
    page_id: Ref,
    input_path: &Path,
    options: &ImageOptions,
    ctx: &ExecContext,
    remaining: usize,
) -> Result<usize, AppError> {
    let format = check_input(input_path)?;
    ctx.check_cancelled()?;
    let direct_jpeg = if format == "jpg" {
        jpeg_to_embed(input_path, options)
    } else {
        None
    };
    ctx.check_cancelled()?;
    let picture = match direct_jpeg {
        Some(picture) => picture,
        None => {
            let mut image = super::formats::decode_file(input_path)?;
            super::formats::hdr::to_display_if_hdr(input_path, &mut image)?;
            ctx.check_cancelled()?;
            if let Some((w, h)) = compute_resize_target(image.width(), image.height(), options) {
                image = image.resize_exact(w, h, image::imageops::FilterType::Lanczos3);
            }
            let (w, h) = (image.width(), image.height());
            let rgb = flatten_rgba_to_rgb_over_white(&image.into_rgba8());
            ctx.check_cancelled()?;
            // JPEG holds at most 65,535 pixels a side.
            let photo = matches!(format.as_str(), "heic" | "avif") && w.max(h) <= 65_535;
            let (data, filter) = if photo {
                (encode_page_jpeg(&rgb, w, h)?, Filter::DctDecode)
            } else {
                (compress_rgb(&rgb, remaining, ctx)?, Filter::FlateDecode)
            };
            PageImage {
                width: w,
                height: h,
                data,
                filter,
                grayscale: false,
                orientation: Orientation::NoTransforms,
            }
        }
    };
    if picture.data.len() > remaining {
        return Err(too_large());
    }
    let image_data = picture.data;
    let (width, height) = if swaps_axes(picture.orientation) {
        (picture.height, picture.width)
    } else {
        (picture.width, picture.height)
    };

    let pages_id = Ref::new(2);
    let image_id = Ref::new(page_id.get() + 1);
    let content_id = Ref::new(page_id.get() + 2);
    let mut page = pdf.page(page_id);
    page.parent(pages_id);
    let (page_w, page_h) = page_size(width, height);
    page.media_box(Rect::new(0.0, 0.0, page_w, page_h));
    page.contents(content_id);
    page.resources().x_objects().pair(Name(b"Im1"), image_id);
    page.finish();

    let mut image_obj = pdf.image_xobject(image_id, &image_data);
    image_obj.width(picture.width as i32);
    image_obj.height(picture.height as i32);
    if picture.grayscale {
        image_obj.color_space().device_gray();
    } else {
        image_obj.color_space().device_rgb();
    }
    image_obj.bits_per_component(8);
    image_obj.filter(picture.filter);
    image_obj.finish();

    let mut content = Content::new();
    content.save_state();
    content.transform(placement(picture.orientation, page_w, page_h));
    content.x_object(Name(b"Im1"));
    content.restore_state();
    pdf.stream(content_id, &content.finish());

    Ok(image_data.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_never_passes_the_200_inch_reader_limit() {
        assert_eq!(page_size(4000, 3000), (4000.0, 3000.0));
        assert_eq!(page_size(28_800, 2000), (14_400.0, 1000.0));
        assert_eq!(page_size(2000, 28_800), (1000.0, 14_400.0));
    }
    use crate::test_utils::create_oriented_jpg;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    // These checks read the writer's own small fixtures by object number.
    // Use the declared stream length so JPEG bytes stay byte-for-byte intact.
    fn stream(pdf: &[u8], id: usize) -> &[u8] {
        fn after<'a>(bytes: &'a [u8], needle: &[u8]) -> &'a [u8] {
            let start = bytes
                .windows(needle.len())
                .position(|w| w == needle)
                .unwrap();
            &bytes[start + needle.len()..]
        }
        let object = after(pdf, format!("\n{id} 0 obj\n").as_bytes());
        let digits = after(object, b"/Length ");
        let end = digits.iter().position(|b| !b.is_ascii_digit()).unwrap();
        let len: usize = std::str::from_utf8(&digits[..end])
            .unwrap()
            .parse()
            .unwrap();
        &after(object, b"stream\n")[..len]
    }

    #[test]
    fn pdf_pages_follow_supplied_order_and_keep_their_own_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["10.png", "1.jpg", "2.png"].map(|name| dir.path().join(name));
        let upright = create_oriented_jpg(1);
        let rotated = create_oriented_jpg(6);
        // All three extensions lie. A sort would also put the pages in the wrong order.
        std::fs::copy(upright.path(), &paths[0]).unwrap();
        image::RgbaImage::from_pixel(2, 1, image::Rgba([0, 0, 0, 0]))
            .save_with_format(&paths[1], image::ImageFormat::Png)
            .unwrap();
        std::fs::copy(rotated.path(), &paths[2]).unwrap();
        validate_pdf_inputs(&paths).unwrap();
        let pdf = images_to_pdf(&paths, &ExecContext::none()).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Kids [3 0 R 6 0 R 9 0 R]"));
        assert!(text.contains("/Count 3"));
        let boxes = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("/MediaBox "))
            .collect::<Vec<_>>();
        assert_eq!(boxes, ["[0 0 32 16]", "[0 0 2 1]", "[0 0 16 32]"]);
        assert_eq!(text.matches("/DCTDecode").count(), 2);
        assert_eq!(text.matches("/FlateDecode").count(), 1);
        assert_eq!(stream(&pdf, 4), std::fs::read(upright.path()).unwrap());
        let rgb = |id| miniz_oxide::inflate::decompress_to_vec_zlib(stream(&pdf, id)).unwrap();
        assert_eq!(rgb(7), [255; 6]);
        // The rotated photo keeps its own bytes; the page turns it.
        assert_eq!(stream(&pdf, 10), std::fs::read(rotated.path()).unwrap());
        assert!(String::from_utf8_lossy(stream(&pdf, 11)).contains("0 -32 16 0 0 32 cm"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    /// The page must show what `apply_orientation` gives, for every EXIF value.
    #[test]
    fn placement_turns_the_picture_as_exif_says() {
        let source = image::RgbImage::from_fn(3, 2, |x, y| image::Rgb([x as u8, y as u8, 9]));
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif).unwrap();
            let mut shown = image::DynamicImage::ImageRgb8(source.clone());
            shown.apply_orientation(orientation);
            let shown = shown.to_rgb8();
            let (w, h) = (shown.width() as f32, shown.height() as f32);
            let [a, b, c, d, e, f] = placement(orientation, w, h);
            for (x, y, pixel) in source.enumerate_pixels() {
                // Pixel centre in the unit square; PDF's y grows upwards.
                let (u, v) = ((x as f32 + 0.5) / 3.0, 1.0 - (y as f32 + 0.5) / 2.0);
                let (px, py) = (a * u + c * v + e, h - (b * u + d * v + f));
                assert_eq!(
                    shown.get_pixel(px as u32, py as u32),
                    pixel,
                    "EXIF {exif}, pixel {x},{y}"
                );
            }
        }
    }

    #[test]
    fn pdf_rejects_bad_page_counts_before_opening_files() {
        for inputs in [vec![], vec![PathBuf::from("missing"); MAX_PAGES + 1]] {
            assert!(matches!(
                validate_pdf_inputs(&inputs),
                Err(AppError::Validate(_))
            ));
            assert!(matches!(
                images_to_pdf(&inputs, &ExecContext::none()),
                Err(AppError::Validate(_))
            ));
        }
    }

    #[test]
    fn pdf_rejects_unreadable_vector_and_oversized_pages() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.png");
        let good = create_oriented_jpg(1);
        let inputs = [good.path().to_owned(), bad.clone()];
        let mut huge = b"qoif".to_vec();
        huge.extend_from_slice(&60_000u32.to_be_bytes());
        huge.extend_from_slice(&60_000u32.to_be_bytes());
        huge.extend_from_slice(&[4, 0]);
        for bytes in [
            b"\x89PNGbad".as_slice(),
            b"%PDF-1.7",
            b"<svg width='1' height='1'></svg>",
            &huge,
        ] {
            std::fs::write(&bad, bytes).unwrap();
            assert!(validate_pdf_inputs(&inputs).is_err());
            let error = images_to_pdf(&inputs, &ExecContext::none()).unwrap_err();
            if bytes == huge {
                assert!(error.to_string().contains("exceed safe limit"));
            }
        }
    }

    #[test]
    fn pdf_output_budget_applies_before_an_oversized_append() {
        let ctx = ExecContext::none();
        let jpg = create_oriented_jpg(1);
        let mut pdf = Pdf::new();
        let before = pdf.len();
        let options = ImageOptions::default();
        assert!(append_page(&mut pdf, Ref::new(3), jpg.path(), &options, &ctx, 1).is_err());
        assert_eq!(pdf.len(), before);
        assert!(compress_rgb(&[0; 100], 2, &ctx).is_err());
        let inputs = [jpg.path(), jpg.path()];
        assert!(document(&inputs, &options, &ctx, 1).is_err());
    }

    #[test]
    fn pdf_cancellation_stops_before_io_between_pages_and_after_the_last_page() {
        let token = CancellationToken::new();
        token.cancel();
        let ctx = ExecContext {
            token: Some(token),
            progress: None,
        };
        assert!(matches!(
            images_to_pdf(&[PathBuf::from("missing")], &ctx),
            Err(AppError::Cancelled)
        ));
        let jpg = create_oriented_jpg(1);
        for stop in [1, 2] {
            let token = CancellationToken::new();
            let ctx = ExecContext {
                token: Some(token.clone()),
                progress: Some(Arc::new(move |percent, _| {
                    if percent >= 50.0 * stop as f32 {
                        token.cancel();
                    }
                })),
            };
            let inputs = [
                jpg.path().to_owned(),
                if stop == 1 {
                    PathBuf::from("missing")
                } else {
                    jpg.path().to_owned()
                },
            ];
            assert!(matches!(
                images_to_pdf(&inputs, &ctx),
                Err(AppError::Cancelled)
            ));
        }
    }

    #[test]
    fn pdf_two_hundred_pages_report_ordered_progress() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tiny.png");
        image::RgbImage::new(2, 3).save(&file).unwrap();
        let inputs = vec![file; 200];
        let reports = Arc::new(Mutex::new(Vec::new()));
        let out = reports.clone();
        let ctx = ExecContext {
            token: None,
            progress: Some(Arc::new(move |p, label| {
                out.lock().unwrap().push((p, label.to_owned()))
            })),
        };
        let pdf = images_to_pdf(&inputs, &ctx).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Count 200") && text.ends_with("%%EOF"));
        assert_eq!(text.matches("/Subtype /Image").count(), 200);
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 200);
        for (i, (percent, label)) in reports.iter().enumerate() {
            assert_eq!(*percent, (i + 1) as f32 * 0.5);
            assert_eq!(label, &format!("Page {}/200", i + 1));
        }
    }

    // ═══════════════════════════════════════════
    // Alpha Flatten Helper Tests
    // ═══════════════════════════════════════════

    #[test]
    fn flatten_alpha_transparent_becomes_white() {
        let mut img = image::RgbaImage::new(1, 1);
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0])); // fully transparent
        let rgb = super::flatten_rgba_to_rgb_over_white(&img);
        assert_eq!(
            rgb,
            vec![255, 255, 255],
            "Fully transparent pixel must become white"
        );
    }

    #[test]
    fn flatten_alpha_semitransparent_composites_correctly() {
        let mut img = image::RgbaImage::new(1, 1);
        // 50% red over white: (255*0.5 + 255*0.5, 0*0.5 + 255*0.5, 0*0.5 + 255*0.5) = (255, 128, 128)
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 128]));
        let rgb = super::flatten_rgba_to_rgb_over_white(&img);
        // alpha = 128/255 ≈ 0.502
        // r = 255*0.502 + 255*0.498 = 255
        // g = 0*0.502 + 255*0.498 ≈ 127
        // b = 0*0.502 + 255*0.498 ≈ 127
        assert_eq!(rgb[0], 255, "Red channel");
        assert!(
            (rgb[1] as i16 - 127).abs() <= 1,
            "Green channel should be ~127, got {}",
            rgb[1]
        );
        assert!(
            (rgb[2] as i16 - 127).abs() <= 1,
            "Blue channel should be ~127, got {}",
            rgb[2]
        );
    }

    #[test]
    fn flatten_alpha_opaque_black_stays_black() {
        let mut img = image::RgbaImage::new(1, 1);
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 255])); // fully opaque black
        let rgb = super::flatten_rgba_to_rgb_over_white(&img);
        assert_eq!(rgb, vec![0, 0, 0], "Fully opaque black must remain black");
    }
}
