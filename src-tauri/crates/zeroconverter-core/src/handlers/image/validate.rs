use super::options::{
    compute_resize_target, ImageOptions, ResizeMode, DDS_FORMATS, MAX_RESIZE_DIMENSION,
};
use crate::app_error::AppError;
use crate::conversion::types::{find_descriptor, ConversionRequest, InputFormat};
use std::path::Path;

/// Checks the GIF header, canvas pixel budget and first frame, returning
/// `Ok(true)` when a second frame is present (animated GIF) and `Ok(false)`
/// for a single-frame static GIF.
pub(super) fn inspect_gif_animation(path: &Path) -> Result<bool, AppError> {
    use image::AnimationDecoder;
    let file = std::fs::File::open(path)
        .map_err(|e| AppError::Validate(format!("Failed to open GIF: {}", e)))?;
    let buffered = std::io::BufReader::new(file);
    let decoder = image::codecs::gif::GifDecoder::new(buffered)
        .map_err(|e| AppError::Validate(format!("Malformed GIF: {}", e)))?;
    // The header gives the canvas size; every frame is decoded at that size,
    // so check the budget before any frame is.
    let (w, h) = image::ImageDecoder::dimensions(&decoder);
    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(w, h))?;
    let mut frames = decoder.into_frames();

    // First frame must exist and be valid
    match frames.next() {
        Some(Ok(_)) => {}
        Some(Err(e)) => return Err(AppError::Validate(format!("Malformed GIF frame: {}", e))),
        None => {
            return Err(AppError::Validate(
                "Malformed GIF: no frames found".to_string(),
            ))
        }
    }

    match frames.next() {
        Some(Ok(_)) => Ok(true),
        Some(Err(e)) => Err(AppError::Validate(format!("Malformed GIF frame: {}", e))),
        None => Ok(false),
    }
}

fn validate_static_gif(path: &Path) -> Result<(), AppError> {
    if inspect_gif_animation(path)? {
        return Err(AppError::Validate(
            "Animated GIF conversion is not supported yet for still images. Convert to MP4, WebM, MKV or MOV to keep animation, or provide a static GIF."
                .to_string(),
        ));
    }
    Ok(())
}

/// An animated PNG keeps its later frames in chunks a still decoder skips,
/// so only the first would survive: refused like an animated GIF. A header
/// that does not read is left to the decoder, which reports it.
fn validate_static_png(path: &Path) -> Result<(), AppError> {
    let Ok(file) = std::fs::File::open(path) else {
        return Ok(());
    };
    let Ok(decoder) = image::codecs::png::PngDecoder::new(std::io::BufReader::new(file)) else {
        return Ok(());
    };
    if decoder.is_apng().unwrap_or(false) {
        return Err(AppError::Validate(
            "Animated PNG conversion is not supported for still images: only the first frame would be kept. Provide a still PNG."
                .to_string(),
        ));
    }
    Ok(())
}

/// Later WebP frames and TIFF pages are dropped by a still decoder, so such
/// a file is refused like an animated GIF. A header that does not read is
/// left to the decoder, which reports it.
fn validate_single_picture(path: &Path, format: &str) -> Result<(), AppError> {
    let Ok(file) = std::fs::File::open(path) else {
        return Ok(());
    };
    let reader = std::io::BufReader::new(file);
    let message = match format {
        "webp" => image::codecs::webp::WebPDecoder::new(reader)
            .is_ok_and(|d| d.has_animation())
            .then_some("Animated WebP conversion is not supported: only the first frame would be kept. Provide a still WebP."),
        "tiff" => tiff_has_more_pages(reader)
            .unwrap_or(false)
            .then_some("This TIFF has more than one page or image, and only the first would be kept. Save each page as its own file, then convert those."),
        _ => None,
    };
    message.map_or(Ok(()), |m| Err(AppError::Validate(m.to_string())))
}

/// Whether a TIFF links a second full image after its first. Reduced-size
/// copies (previews) and transparency masks do not count.
fn tiff_has_more_pages(mut r: impl std::io::Read + std::io::Seek) -> std::io::Result<bool> {
    use std::io::SeekFrom;
    let mut head = [0u8; 16];
    r.read_exact(&mut head[..8])?;
    let le = &head[..2] == b"II";
    let big = head[if le { 2 } else { 3 }] == 43;
    if big {
        r.read_exact(&mut head[8..])?;
    }
    let number = |b: &[u8]| {
        let add = |n: u64, b: &u8| (n << 8) | u64::from(*b);
        if le {
            b.iter().rev().fold(0, add)
        } else {
            b.iter().fold(0, add)
        }
    };
    // Classic: 2-byte count, 12-byte entries, 4-byte link. BigTIFF: 8, 20, 8.
    let (count_len, entry_len, link_len) = if big { (8, 20, 8) } else { (2, 12, 4) };
    let mut at = number(if big { &head[8..16] } else { &head[4..8] });
    // The bound also ends a chain of links that loops.
    for index in 0..64 {
        if at == 0 {
            return Ok(false);
        }
        r.seek(SeekFrom::Start(at))?;
        let mut word = [0u8; 8];
        r.read_exact(&mut word[..count_len])?;
        let count = number(&word[..count_len]);
        if count > 4096 {
            return Ok(false);
        }
        let mut entries = vec![0u8; count as usize * entry_len];
        r.read_exact(&mut entries)?;
        // NewSubfileType: bit 0 is a reduced-size copy, bit 2 a mask.
        let kind = entries
            .chunks_exact(entry_len)
            .find(|e| number(&e[..2]) == 254)
            .map_or(0, |e| number(&e[entry_len - link_len..][..4]));
        if index > 0 && kind & 0b101 == 0 {
            return Ok(true);
        }
        r.read_exact(&mut word[..link_len])?;
        at = number(&word[..link_len]);
    }
    Ok(false)
}

/// Refuses a source that holds more pictures than a still output keeps.
pub(super) fn validate_static(path: &Path, format: &str) -> Result<(), AppError> {
    match format {
        "gif" => validate_static_gif(path),
        "png" => validate_static_png(path),
        _ => validate_single_picture(path, format),
    }
}

const MAX_ICO_DIMENSION: u32 = 256;

pub fn validate_image_conversion(
    request: &ConversionRequest,
    _input_format: &InputFormat,
) -> Result<(), AppError> {
    let input_path = Path::new(&request.input_path);
    if !input_path.exists() {
        return Err(AppError::Validate(format!(
            "Input file does not exist: {}",
            request.input_path
        )));
    }

    let output_format = &request.output_format.0;
    let output_id = match find_descriptor(super::formats::all_descriptors(), output_format) {
        Some(d) if d.can_write => d.id,
        _ => {
            return Err(AppError::Validate(format!(
                "Unsupported output format: {}",
                output_format
            )));
        }
    };

    if !super::is_video_target(output_id) {
        validate_static(input_path, &_input_format.0)?;
    } else if _input_format.0 == "gif" {
        inspect_gif_animation(input_path)?;
    }

    // The same rule `capabilities` advertises (`super::route_allowed`).
    let input_id = find_descriptor(super::formats::all_descriptors(), &_input_format.0)
        .filter(|d| d.can_read)
        .map(|d| d.id);
    match input_id {
        Some(input_id) if super::route_allowed(input_id, output_id) => {}
        Some("ico") => {
            return Err(AppError::Validate(
                "ICO to ICO conversion is not supported. Convert to a raster format instead."
                    .to_string(),
            ));
        }
        _ if output_id == "pdf" => {
            return Err(AppError::Validate(format!(
                "{} to PDF conversion is not supported (requires a readable raster input).",
                _input_format.0.to_uppercase()
            )));
        }
        _ => {
            return Err(AppError::Validate(format!(
                "{} to {} conversion is not supported.",
                _input_format.0.to_uppercase(),
                output_id.to_uppercase()
            )));
        }
    }

    if super::is_video_target(output_id) {
        if let Some(q) = request.options.get("quality").filter(|q| !q.is_null()) {
            if !q.as_u64().is_some_and(|q| (1..=100).contains(&q)) {
                return Err(AppError::Validate(format!(
                    "Quality must be between 1 and 100, got: {q}"
                )));
            }
        }
        if let Some(h) = request
            .options
            .get(crate::handlers::video::MAX_HEIGHT.key)
            .filter(|h| !h.is_null())
        {
            if !h.as_u64().is_some_and(|h| (144..=4320).contains(&h)) {
                return Err(AppError::Validate(format!(
                    "Maximum height must be between 144 and 4320 pixels, got: {h}"
                )));
            }
        }
        return Ok(());
    }

    let options: ImageOptions = serde_json::from_value(request.options.clone())
        .map_err(|e| AppError::Validate(format!("Invalid options: {}", e)))?;

    if options.quality == 0 || options.quality > 100 {
        return Err(AppError::Validate(format!(
            "Quality must be between 1 and 100, got: {}",
            options.quality
        )));
    }

    if let Some(format) = options
        .dds_format
        .as_deref()
        .filter(|_| output_format.eq_ignore_ascii_case("dds"))
    {
        if !DDS_FORMATS.iter().any(|f| f.eq_ignore_ascii_case(format)) {
            return Err(AppError::Validate(format!(
                "Unknown DDS compression \"{format}\"; use one of {}",
                DDS_FORMATS.join(", ")
            )));
        }
    }

    if let Some(mode) = options
        .webp_mode
        .as_deref()
        .filter(|_| output_format.eq_ignore_ascii_case("webp"))
    {
        if !["lossless", "lossy"]
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mode))
        {
            return Err(AppError::Validate(format!(
                "Unknown WebP mode \"{mode}\"; use lossless or lossy"
            )));
        }
    }

    let validate_dim = |dim: Option<u32>, name: &str| -> Result<(), AppError> {
        let val = dim.ok_or_else(|| {
            AppError::Validate(format!("{} is required for this resize mode", name))
        })?;
        if val == 0 {
            return Err(AppError::Validate(format!(
                "{} must be greater than 0",
                name
            )));
        }
        if val > MAX_RESIZE_DIMENSION {
            return Err(AppError::Validate(format!(
                "{} must not exceed {}",
                name, MAX_RESIZE_DIMENSION
            )));
        }
        Ok(())
    };

    match options.resize_mode {
        ResizeMode::None => {}
        ResizeMode::MaxWidth => validate_dim(options.resize_width, "resize_width")?,
        ResizeMode::MaxHeight => validate_dim(options.resize_height, "resize_height")?,
        ResizeMode::FitBox => {
            validate_dim(options.resize_width, "resize_width")?;
            validate_dim(options.resize_height, "resize_height")?;
        }
    }

    // Check image dimensions against memory safety limit.
    // Route by resolved input format: SVG uses its own parser, raster uses image crate.
    let dims = if _input_format.0 == "svg" {
        super::svg::validate_svg_dimensions(input_path)?
    } else {
        crate::image_limits::validate_image_dimensions(input_path)?
    };

    // ICO output: enforce 256x256 max (same-format ICO → ICO is refused above)
    if output_id == "ico" {
        let side = dims.width.min(dims.height);
        let (w, h) = if options.ico_crop {
            (side, side)
        } else {
            (dims.width, dims.height)
        };
        let (final_w, final_h) = compute_resize_target(w, h, &options).unwrap_or((w, h));

        if final_w > MAX_ICO_DIMENSION || final_h > MAX_ICO_DIMENSION {
            return Err(AppError::IcoTooLarge {
                width: final_w,
                height: final_h,
                max: MAX_ICO_DIMENSION,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::types::{AssetFamily, OutputFormat};
    use serde_json::json;

    fn make_real_png() -> tempfile::NamedTempFile {
        use image::{ImageBuffer, RgbImage};
        let img: RgbImage = ImageBuffer::from_fn(2, 2, |_, _| image::Rgb([128, 128, 128]));
        let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        img.save(f.path()).unwrap();
        f
    }

    fn make_request(
        input: &str,
        output: &str,
        format: &str,
        quality: u8,
        overwrite: bool,
    ) -> ConversionRequest {
        ConversionRequest {
            family: AssetFamily::Image,
            input_path: input.to_string(),
            output_path: output.to_string(),
            output_root: "/".to_string(),
            output_format: OutputFormat(format.to_string()),
            options: json!({ "quality": quality, "overwrite": overwrite }),
        }
    }

    // ═══════════════════════════════════════════
    // Happy Path
    // ═══════════════════════════════════════════

    #[test]
    fn validate_accepts_valid_png_to_webp() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output_test.webp",
            "webp",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_valid_png_to_jpg() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output_test.jpg",
            "jpg",
            90,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_uppercase_output_format() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output_test.png",
            "PNG",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_ico_input() {
        let input = make_real_png(); // Use dummy file to pass exists check
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output_test.png",
            "png",
            80,
            false,
        );
        let input_format = InputFormat("ico".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    // ═══════════════════════════════════════════
    // Input Validation
    // ═══════════════════════════════════════════

    #[test]
    fn validate_rejects_nonexistent_input_file() {
        let req = make_request(
            "/nonexistent/phantom_file.png",
            "/tmp/output.webp",
            "webp",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("does not exist"),
            "Expected 'does not exist', got: {}",
            err
        );
    }

    /// A text file named `.png` is refused by the check, with a typed error,
    /// not accepted by its name and refused later by the conversion.
    #[test]
    fn a_text_file_named_png_fails_validation() {
        let mut input = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        std::io::Write::write_all(&mut input, b"Hello, this is not an image file at all.").unwrap();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output_test.webp",
            "webp",
            80,
            false,
        );
        let result = crate::conversion::registry::ConverterRegistry::standard()
            .validate(AssetFamily::Image, &req);
        assert!(
            matches!(&result, Err(AppError::Probe(m)) if m.contains("unknown image format")),
            "{result:?}"
        );
        // The dimension check alone says the same, not the image crate's guess.
        let dims = crate::image_limits::read_image_dimensions(input.path());
        assert!(
            matches!(&dims, Err(AppError::Probe(m)) if m.contains("unknown image format")),
            "{dims:?}"
        );
    }

    // ═══════════════════════════════════════════
    // Output Format Validation
    // ═══════════════════════════════════════════

    #[test]
    fn validate_rejects_unsupported_output_format_gif() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.gif",
            "gif",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unsupported output format"));
    }

    #[test]
    fn validate_accepts_output_format_bmp() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.bmp",
            "bmp",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_accepts_output_format_tiff() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.tiff",
            "tiff",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_accepts_output_format_tif_alias() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.tiff",
            "tif", // Alias
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_accepts_png_to_ico_with_valid_size() {
        // 2x2 PNG fits within 256x256 — ICO output must accept
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_rejects_ico_to_ico_same_format() {
        let input = make_real_png(); // dummy file for exists check
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("ico".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("ICO to ICO conversion is not supported"));
    }

    #[test]
    fn validate_rejects_oversized_ico_output_without_resize() {
        // Create a 500x500 PNG — exceeds 256x256 ICO limit
        use image::{ImageBuffer, RgbImage};
        let img: RgbImage = ImageBuffer::from_fn(500, 500, |_, _| image::Rgb([128, 128, 128]));
        let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        img.save(f.path()).unwrap();

        let req = make_request(
            f.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("ICO output requires dimensions up to 256x256"));
    }

    #[test]
    fn validate_accepts_oversized_input_with_fit_box_256() {
        // 500x500 PNG with fit-box 256x256 → planned output 256x256 → accepted
        use image::{ImageBuffer, RgbImage};
        let img: RgbImage = ImageBuffer::from_fn(500, 500, |_, _| image::Rgb([128, 128, 128]));
        let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        img.save(f.path()).unwrap();

        let mut req = make_request(
            f.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        req.options = json!({
            "quality": 80,
            "overwrite": false,
            "resize_mode": "fit_box",
            "resize_width": 256,
            "resize_height": 256
        });
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_rejects_resize_above_256_for_ico() {
        // 500x500 PNG with resize 512x512 → planned output 500x500 (not downsized) → reject
        // Actually compute_resize_target won't downscale if already <= target.
        // Use 500x500 input + fit_box 512x512 → no resize (500 <= 512) → 500x500 > 256 → reject
        use image::{ImageBuffer, RgbImage};
        let img: RgbImage = ImageBuffer::from_fn(500, 500, |_, _| image::Rgb([128, 128, 128]));
        let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        img.save(f.path()).unwrap();

        let mut req = make_request(
            f.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        req.options = json!({
            "quality": 80,
            "overwrite": false,
            "resize_mode": "fit_box",
            "resize_width": 512,
            "resize_height": 512
        });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("ICO output requires dimensions up to 256x256"));
    }

    #[test]
    fn validate_accepts_exactly_256x256_for_ico() {
        use image::{ImageBuffer, RgbImage};
        let img: RgbImage = ImageBuffer::from_fn(256, 256, |_, _| image::Rgb([128, 128, 128]));
        let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        img.save(f.path()).unwrap();

        let req = make_request(
            f.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_rejects_unknown_output_format() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.xyz",
            "xyz",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
    }

    #[test]
    fn validate_rejects_unsupported_output_format_heif() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.heic",
            "heif",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
    }

    #[test]
    fn validate_rejects_empty_output_format() {
        let input = make_real_png();
        let req = make_request(input.path().to_str().unwrap(), "/tmp/output", "", 80, false);
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
    }

    // ═══════════════════════════════════════════
    // Options Validation
    // ═══════════════════════════════════════════

    #[test]
    fn validate_rejects_malformed_options_json() {
        let input = make_real_png();
        let req = ConversionRequest {
            family: AssetFamily::Image,
            input_path: input.path().to_str().unwrap().to_string(),
            output_path: "/tmp/output.webp".to_string(),
            output_root: "/tmp".to_string(),
            output_format: OutputFormat("webp".to_string()),
            options: json!({ "quality": "not_a_number" }),
        };
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Invalid options"),
            "Expected options error, got: {}",
            err
        );
    }

    #[test]
    fn validate_rejects_quality_zero() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.webp",
            "webp",
            0,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("between 1 and 100"));
    }

    #[test]
    fn validate_rejects_quality_above_100() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.jpg",
            "jpg",
            101,
            false,
        );
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("between 1 and 100"));

        let req_max = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.jpg",
            "jpg",
            255,
            false,
        );
        let result_max = validate_image_conversion(&req_max, &input_format);
        assert!(result_max.is_err());
        assert!(result_max
            .unwrap_err()
            .to_string()
            .contains("between 1 and 100"));
    }

    #[test]
    fn validate_accepts_quality_bounds() {
        let input = make_real_png();
        let req_min = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.jpg",
            "jpg",
            1,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req_min, &input_format).is_ok());

        let req_max = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.jpg",
            "jpg",
            100,
            false,
        );
        assert!(validate_image_conversion(&req_max, &input_format).is_ok());
    }

    // ═══════════════════════════════════════════
    // Resize Validation Tests
    // ═══════════════════════════════════════════

    #[test]
    fn validate_rejects_max_width_without_width() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "max_width" });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("resize_width is required"));
    }

    #[test]
    fn validate_rejects_max_height_without_height() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "max_height" });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("resize_height is required"));
    }

    #[test]
    fn validate_rejects_fit_box_missing_width_or_height() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "fit_box", "resize_width": 100 });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("resize_height is required"));

        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "fit_box", "resize_height": 100 });
        let result2 = validate_image_conversion(&req, &input_format);
        assert!(result2.is_err());
        assert!(result2
            .unwrap_err()
            .to_string()
            .contains("resize_width is required"));
    }

    #[test]
    fn validate_rejects_zero_dimension() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "max_width", "resize_width": 0 });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("must be greater than 0"));
    }

    #[test]
    fn validate_rejects_dimension_above_16384() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "max_width", "resize_width": 16385 });
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("must not exceed 16384"));
    }

    #[test]
    fn validate_rejects_malformed_resize_mode() {
        let input = make_real_png();
        let mut req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        req.options = json!({ "quality": 80, "overwrite": false, "resize_mode": "fitbox" }); // malformed
        let input_format = InputFormat("png".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid options"));
    }

    // ═══════════════════════════════════════════
    // GIF Validation Tests
    // ═══════════════════════════════════════════

    fn make_static_gif() -> tempfile::NamedTempFile {
        let mut file = tempfile::Builder::new().suffix(".gif").tempfile().unwrap();
        // 1x1 static GIF
        let data = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
        use std::io::Write;
        file.write_all(data).unwrap();
        file
    }

    fn make_animated_gif() -> tempfile::NamedTempFile {
        let mut file = tempfile::Builder::new().suffix(".gif").tempfile().unwrap();
        // Mock animated gif (two frames)
        let data = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00!\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00!\xf9\x04\x09\x0a\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02L\x01\x00!\xf9\x04\x09\x0a\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02L\x01\x00;";
        use std::io::Write;
        file.write_all(data).unwrap();
        file
    }

    fn make_malformed_gif() -> tempfile::NamedTempFile {
        let mut file = tempfile::Builder::new().suffix(".gif").tempfile().unwrap();
        // Corrupt GIF
        let data = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
        use std::io::Write;
        file.write_all(data).unwrap();
        file
    }

    #[test]
    fn validate_accepts_static_gif() {
        let input = make_static_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    /// Two frames, red then blue: every still target kept only the red one.
    /// A second page after the first, linked the way TIFF writers do, with
    /// `kind` as its NewSubfileType (tag 254).
    fn two_page_tiff(dir: &Path, kind: u32) -> std::path::PathBuf {
        let mut bytes = Vec::new();
        image::RgbImage::new(4, 4)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Tiff,
            )
            .unwrap();
        assert_eq!(&bytes[..4], b"II*\0");
        let ifd = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes(bytes[ifd..ifd + 2].try_into().unwrap());
        let link = ifd + 2 + usize::from(count) * 12;
        let entries = bytes[ifd + 2..link].to_vec();
        bytes.resize(bytes.len().next_multiple_of(2), 0);
        let second = bytes.len() as u32;
        bytes[link..link + 4].copy_from_slice(&second.to_le_bytes());
        bytes.extend((count + 1).to_le_bytes());
        bytes.extend([254, 0, 4, 0, 1, 0, 0, 0]);
        bytes.extend(kind.to_le_bytes());
        bytes.extend(entries);
        bytes.extend([0; 4]);
        let path = dir.join("scan.tiff");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_multi_page_tiff_is_refused_but_a_preview_or_mask_is_not() {
        let dir = tempfile::tempdir().unwrap();
        for (kind, refused) in [(0, true), (2, true), (1, false), (4, false)] {
            let path = two_page_tiff(dir.path(), kind);
            for target in ["png", "pdf"] {
                let output = dir.path().join("out").to_string_lossy().into_owned();
                let request = make_request(path.to_str().unwrap(), &output, target, 80, false);
                let result = validate_image_conversion(&request, &InputFormat("tiff".into()));
                assert_eq!(result.is_err(), refused, "{kind} {target}: {result:?}");
            }
            let pdf = super::super::pdf::validate_pdf_inputs(&[path]);
            assert_eq!(pdf.is_err(), refused, "{kind}: {pdf:?}");
        }
    }

    #[test]
    fn an_animated_webp_is_refused_and_a_still_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.webp");
        image::RgbImage::new(4, 4).save(&path).unwrap();
        assert!(validate_static(&path, "webp").is_ok());
        let still = std::fs::read(&path).unwrap();
        let frame = &still[12..]; // the VP8L chunk, header included
        let size = [3, 0, 0, 3, 0, 0]; // 4 x 4, stored minus one
        let mut body = b"WEBPVP8X\x0a\0\0\0\x02\0\0\0".to_vec();
        body.extend(size);
        body.extend(b"ANIM\x06\0\0\0\0\0\0\0\0\0");
        for _ in 0..2 {
            body.extend(b"ANMF");
            body.extend((16 + frame.len() as u32).to_le_bytes());
            body.extend([0; 6]);
            body.extend(size);
            body.extend([100, 0, 0, 0]);
            body.extend(frame);
        }
        let mut file = b"RIFF".to_vec();
        file.extend((body.len() as u32).to_le_bytes());
        file.extend(body);
        std::fs::write(&path, file).unwrap();
        let error = validate_static(&path, "webp").unwrap_err().to_string();
        assert!(error.contains("Animated WebP"), "{error}");
    }

    #[test]
    fn validate_rejects_animated_png() {
        fn png(color: [u8; 3]) -> Vec<u8> {
            let img = image::RgbImage::from_pixel(2, 2, image::Rgb(color));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        }
        fn chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
            let mut out = Vec::new();
            let mut i = 8;
            while i + 8 <= png.len() {
                let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
                let kind = png[i + 4..i + 8].try_into().unwrap();
                out.push((kind, png[i + 8..i + 8 + len].to_vec()));
                i += 12 + len;
            }
            out
        }
        fn crc(bytes: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in bytes {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 == 1 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn put(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend(kind);
            out.extend(data);
            let sum = crc(&out[start..]);
            out.extend(sum.to_be_bytes());
        }
        fn fctl(seq: u32) -> Vec<u8> {
            let mut d = Vec::new();
            for v in [seq, 2, 2, 0, 0] {
                d.extend(v.to_be_bytes());
            }
            d.extend([0, 1, 0, 10, 0, 0]); // 1/10 s, no dispose, no blend
            d
        }
        let red = chunks(&png([255, 0, 0]));
        let blue = chunks(&png([0, 0, 255]));
        let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
        put(&mut apng, b"IHDR", &red[0].1);
        put(&mut apng, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
        put(&mut apng, b"fcTL", &fctl(0));
        for (kind, data) in red.iter().filter(|(k, _)| k == b"IDAT") {
            put(&mut apng, kind, data);
        }
        put(&mut apng, b"fcTL", &fctl(1));
        for (_, data) in blue.iter().filter(|(k, _)| k == b"IDAT") {
            let mut fdat = 2u32.to_be_bytes().to_vec();
            fdat.extend(data);
            put(&mut apng, b"fdAT", &fdat);
        }
        put(&mut apng, b"IEND", &[]);
        let file = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        std::fs::write(file.path(), &apng).unwrap();
        // The frames are real: the APNG reader sees both.
        {
            use image::AnimationDecoder;
            let reader = std::io::BufReader::new(std::fs::File::open(file.path()).unwrap());
            let decoder = image::codecs::png::PngDecoder::new(reader).unwrap();
            assert_eq!(decoder.apng().unwrap().into_frames().count(), 2);
        }

        let input_format = InputFormat("png".to_string());
        for target in ["webp", "jpg", "ktx2", "pdf"] {
            let req = make_request(
                file.path().to_str().unwrap(),
                &format!("/tmp/output.{target}"),
                target,
                80,
                false,
            );
            let err = validate_image_conversion(&req, &input_format).unwrap_err();
            assert!(err.to_string().contains("Animated PNG"), "{target}: {err}");
        }
        assert!(super::super::validate_pdf_inputs(&[file.path().to_owned()]).is_err());
        // A still PNG still passes.
        let still = make_real_png();
        let req = make_request(
            still.path().to_str().unwrap(),
            "/tmp/output.webp",
            "webp",
            80,
            false,
        );
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_rejects_animated_gif() {
        let input = make_animated_gif();
        assert!(super::super::validate_pdf_inputs(&[input.path().to_owned()]).is_err());
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Animated GIF conversion is not supported yet"));
    }

    #[test]
    fn gif_canvas_past_the_budget_is_refused_before_decoding() {
        // 12000 x 9000 canvas (108 MP) holding one 1x1 frame: small file,
        // huge decode. Must be refused from the header alone.
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&12_000u16.to_le_bytes());
        bytes.extend_from_slice(&9_000u16.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0x80]);
        bytes.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
        let mut f = tempfile::Builder::new().suffix(".gif").tempfile().unwrap();
        std::io::Write::write_all(&mut f, &bytes).unwrap();

        let err = validate_static_gif(f.path()).unwrap_err().to_string();
        assert!(err.contains("exceed safe limit"), "{err}");
    }

    #[test]
    fn validate_rejects_malformed_gif() {
        let input = make_malformed_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.png",
            "png",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Malformed GIF"));
    }

    #[test]
    fn validate_rejects_gif_output() {
        let input = make_static_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.gif",
            "gif",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string()); // Does not matter, output will fail
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported output format"));
    }

    #[test]
    fn validate_gif_to_ico_enforces_size() {
        let input = make_static_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        // Since my make_static_gif is 1x1, this should be allowed
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_animated_gif_to_video_containers_and_rejects_png_to_video() {
        let anim = make_animated_gif();
        let gif_in = InputFormat("gif".to_string());
        for target in ["mp4", "m4v", "webm", "mkv", "mov"] {
            let req = make_request(
                anim.path().to_str().unwrap(),
                &format!("/tmp/output.{target}"),
                target,
                90,
                false,
            );
            assert!(
                validate_image_conversion(&req, &gif_in).is_ok(),
                "animated gif -> {target}"
            );
        }

        let png = make_real_png();
        let png_in = InputFormat("png".to_string());
        let req_png = make_request(
            png.path().to_str().unwrap(),
            "/tmp/output.mp4",
            "mp4",
            90,
            false,
        );
        assert!(validate_image_conversion(&req_png, &png_in).is_err());
    }

    #[test]
    fn validate_animated_gif_to_ico_rejects_early() {
        let input = make_animated_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.ico",
            "ico",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        // Must reject as animated, NOT as ICO validation or dimension check
        assert!(err_msg.contains("Animated GIF conversion is not supported yet"));
    }

    // ═══════════════════════════════════════════
    // PDF Output Validation Tests
    // ═══════════════════════════════════════════

    #[test]
    fn validate_accepts_png_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("png".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_jpg_to_pdf() {
        let input = make_real_png(); // dummy file for exists check
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("jpg".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_jpeg_alias_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("jpeg".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_webp_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("webp".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_rejects_svg_to_pdf() {
        // Must use a real SVG file so SVG-specific validation passes before the PDF gate
        let svg_content = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="red"/></svg>"#;
        let mut input = tempfile::Builder::new().suffix(".svg").tempfile().unwrap();
        std::io::Write::write_all(&mut input, svg_content.as_bytes()).unwrap();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("svg".to_string());
        let result = validate_image_conversion(&req, &input_format);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("to PDF conversion is not supported"),
            "Expected PDF rejection for SVG, got: {}",
            err
        );
    }

    #[test]
    fn validate_accepts_gif_to_pdf() {
        let input = make_static_gif();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("gif".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_ico_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("ico".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_bmp_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("bmp".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }

    #[test]
    fn validate_accepts_tiff_to_pdf() {
        let input = make_real_png();
        let req = make_request(
            input.path().to_str().unwrap(),
            "/tmp/output.pdf",
            "pdf",
            80,
            false,
        );
        let input_format = InputFormat("tiff".to_string());
        assert!(validate_image_conversion(&req, &input_format).is_ok());
    }
}
