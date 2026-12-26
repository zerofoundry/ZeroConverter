// The everyday raster formats the `image` crate reads and writes: PNG, JPG,
// WebP, BMP, TIFF, ICO, and GIF (read only). One small module each, the same
// shape as `qoi.rs`; what differs is the signature and how a float or
// alpha image is brought to something the encoder accepts.
use super::ImageFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::FormatDescriptor;
use crate::handlers::image::options;
use crate::handlers::image::options::ImageOptions;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat};
use std::borrow::Cow;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

const fn descriptor(
    id: &'static str,
    aliases: &'static [&'static str],
    can_write: bool,
) -> FormatDescriptor {
    FormatDescriptor {
        id,
        canonical_extension: id,
        aliases,
        can_read: true,
        can_write,
    }
}

pub static PNG: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("png", &[], true),
    sniff: |h| h.starts_with(&[0x89, 0x50, 0x4E, 0x47]),
    dimensions: |p| dimensions(p, ImageFormat::Png),
    decode: Some(|p| decode(p, ImageFormat::Png)),
    encode: Some(|img, o| write_tagged(&float_to_int(img, true), ImageFormat::Png, o)),
    options: &[],
};

pub static JPG: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("jpg", &["jpeg"], true),
    sniff: |h| h.starts_with(&[0xFF, 0xD8, 0xFF]),
    dimensions: |p| dimensions(p, ImageFormat::Jpeg),
    decode: Some(|p| decode(p, ImageFormat::Jpeg)),
    encode: Some(encode_jpg),
    options: &[&options::QUALITY],
};

pub static WEBP: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("webp", &[], true),
    sniff: |h| h.len() >= 12 && h.starts_with(b"RIFF") && &h[8..12] == b"WEBP",
    dimensions: |p| dimensions(p, ImageFormat::WebP),
    decode: Some(|p| decode(p, ImageFormat::WebP)),
    encode: Some(encode_webp),
    options: &[&options::WEBP_MODE, &options::WEBP_QUALITY],
};

pub static BMP: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("bmp", &[], true),
    sniff: |h| h.starts_with(b"BM"),
    dimensions: |p| dimensions(p, ImageFormat::Bmp),
    decode: Some(|p| decode(p, ImageFormat::Bmp)),
    encode: Some(|img, _| write(&float_to_int(img, false), ImageFormat::Bmp)),
    options: &[],
};

/// Classic TIFF (`II*\0`, `MM\0*`) and BigTIFF (`II+\0`, `MM\0+`, 64-bit
/// offsets), which the `tiff` crate reads too.
pub static TIFF: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("tiff", &["tif"], true),
    sniff: |h| {
        [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
            .iter()
            .any(|magic| h.starts_with(*magic))
    },
    dimensions: |p| dimensions(p, ImageFormat::Tiff),
    decode: Some(|p| decode(p, ImageFormat::Tiff)),
    encode: Some(|img, o| write_tagged(&float_to_int(img, true), ImageFormat::Tiff, o)),
    options: &[],
};

/// ICO: `00 00 01 00` and at least one image. Cursor files (`02 00`) and
/// empty icons are refused by the probe with their own message.
pub static ICO: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("ico", &[], true),
    sniff: |h| {
        h.len() >= 6
            && h.starts_with(&[0x00, 0x00, 0x01, 0x00])
            && u16::from_le_bytes([h[4], h[5]]) > 0
    },
    dimensions: |p| dimensions(p, ImageFormat::Ico),
    decode: Some(|p| decode(p, ImageFormat::Ico)),
    // The encoder needs RGBA8; JPG or BMP sources have no alpha.
    encode: Some(|img, _| {
        let rgba = DynamicImage::ImageRgba8(float_to_int(img, false).to_rgba8());
        write(&rgba, ImageFormat::Ico)
    }),
    options: &[&options::ICO_CROP],
};

/// GIF is read only, and only a single frame (validation refuses animation).
pub static GIF: ImageFormatModule = ImageFormatModule {
    descriptor: descriptor("gif", &[], false),
    sniff: |h| h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a"),
    dimensions: |p| dimensions(p, ImageFormat::Gif),
    decode: Some(|p| decode(p, ImageFormat::Gif)),
    encode: None,
    options: &[],
};

fn open(path: &Path) -> Result<BufReader<std::fs::File>, AppError> {
    std::fs::File::open(path)
        .map(BufReader::new)
        .map_err(|e| AppError::Io(format!("Failed to open image: {}", e)))
}

/// Header dimensions as a viewer shows the image: an EXIF orientation that
/// turns it a quarter (phone photos) swaps width and height, so the pixel
/// budget, resize targets and ICO limits all see the decoded size.
fn dimensions(path: &Path, format: ImageFormat) -> Result<(u32, u32), AppError> {
    let mut decoder = image::ImageReader::with_format(open(path)?, format)
        .into_decoder()
        .map_err(|e| AppError::Probe(format!("Failed to read image dimensions: {}", e)))?;
    let (w, h) = decoder.dimensions();
    Ok(if swaps_axes(orientation(&mut decoder)) {
        (h, w)
    } else {
        (w, h)
    })
}

/// Decodes and applies the EXIF orientation (JPEG, TIFF, WebP, PNG eXIf),
/// so outputs look as viewers show the original; the EXIF they carry says
/// Orientation 1 (`super::super::exif`).
fn decode(path: &Path, format: ImageFormat) -> Result<DynamicImage, AppError> {
    let mut decoder = image::ImageReader::with_format(open(path)?, format)
        .into_decoder()
        .map_err(|e| AppError::Execute(format!("Failed to decode image: {}", e)))?;
    let orientation = orientation(&mut decoder);
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| AppError::Execute(format!("Failed to decode image: {}", e)))?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// The raw EXIF block (TIFF bytes) of a JPEG, PNG or WebP, if it has one.
pub(crate) fn exif(path: &Path, format: ImageFormat) -> Option<Vec<u8>> {
    let mut decoder = image::ImageReader::with_format(open(path).ok()?, format)
        .into_decoder()
        .ok()?;
    decoder.exif_metadata().ok().flatten()
}

/// The embedded colour profile of a JPEG, PNG, WebP or TIFF, when it is an
/// RGB one and `img`, the decoded picture, has colour: a CMYK or gray
/// profile does not describe the RGB values the outputs hold.
pub(crate) fn rgb_profile(path: &Path, format: &str, img: &DynamicImage) -> Option<Vec<u8>> {
    let format = match format {
        "jpg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::WebP,
        "tiff" => ImageFormat::Tiff,
        _ => return None,
    };
    let mut decoder = image::ImageReader::with_format(open(path).ok()?, format)
        .into_decoder()
        .ok()?;
    let icc = decoder.icc_profile().ok().flatten()?;
    // The header names the colour space at byte 16.
    (img.color().has_color() && icc.get(16..20) == Some(b"RGB ")).then_some(icc)
}

/// A malformed EXIF block is ignored, as viewers do, rather than failing the file.
pub(crate) fn orientation(decoder: &mut impl ImageDecoder) -> Orientation {
    decoder.orientation().unwrap_or(Orientation::NoTransforms)
}

pub(crate) fn swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// What a JPEG's frame header says, read without decoding or buffering the
/// file (`read_jpeg_header`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JpegHeader {
    pub width: u32,
    pub height: u32,
    /// Colour components: 1 gray, 3 YCbCr or RGB, 4 CMYK or YCCK.
    pub components: u8,
    /// Bits per sample: 8, or 12 in extended JPEGs.
    pub precision: u8,
    /// The SOF marker: 0xC0 baseline, 0xC1 extended, 0xC2 progressive, ...
    pub sof: u8,
}

impl JpegHeader {
    /// A frame every PDF reader decodes as `/DCTDecode` under DeviceGray or
    /// DeviceRGB: Huffman-coded, 8-bit, one or three components.
    pub(crate) fn embeddable_in_pdf(&self) -> bool {
        matches!(self.sof, 0xC0..=0xC2) && self.precision == 8 && matches!(self.components, 1 | 3)
    }
}

/// Segments walked before giving up; real files have a few dozen.
const JPEG_MAX_SEGMENTS: usize = 4096;
/// Stray bytes skipped between segments before giving up.
const JPEG_MAX_STRAY_BYTES: usize = 64 * 1024;

fn jpeg_header_error(what: &str) -> AppError {
    AppError::Probe(format!("Unreadable JPEG header: {what}"))
}

fn read_byte<R: Read>(r: &mut R) -> Result<u8, AppError> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|_| jpeg_header_error("the file ends before the frame header"))?;
    Ok(b[0])
}

/// Reads the frame header (SOF) of a JPEG. Segments before it are skipped
/// by seeking, so only a few hundred bytes are read whatever the file's
/// size. A scan (SOS) or the end (EOI) before any SOF is an error. Like
/// libjpeg, fill bytes (`FF FF`) and stray bytes between segments are
/// skipped.
///
/// Used only to decide whether a JPEG can be embedded in a PDF as it is;
/// any error there means "decode it instead", never a refusal.
pub(crate) fn read_jpeg_header<R: Read + Seek>(r: &mut R) -> Result<JpegHeader, AppError> {
    if read_byte(r)? != 0xFF || read_byte(r)? != 0xD8 {
        return Err(jpeg_header_error("no start-of-image marker"));
    }
    let mut stray = 0usize;
    for _ in 0..JPEG_MAX_SEGMENTS {
        let mut b = read_byte(r)?;
        while b != 0xFF {
            stray += 1;
            if stray > JPEG_MAX_STRAY_BYTES {
                return Err(jpeg_header_error("too many stray bytes between segments"));
            }
            b = read_byte(r)?;
        }
        let mut marker = read_byte(r)?;
        while marker == 0xFF {
            marker = read_byte(r)?;
        }
        match marker {
            // A stuffed zero, TEM and RSTn have no length.
            0x00 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => return Err(jpeg_header_error("no frame header before the image data")),
            _ => {}
        }
        let length = u16::from_be_bytes([read_byte(r)?, read_byte(r)?]);
        if length < 2 {
            return Err(jpeg_header_error("a segment length is too short"));
        }
        let body = i64::from(length - 2);
        // SOF0..SOF15, except DHT (C4), JPG (C8) and DAC (CC).
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if !is_sof {
            r.seek(SeekFrom::Current(body))
                .map_err(|_| jpeg_header_error("a segment runs past the end"))?;
            continue;
        }
        if body < 6 {
            return Err(jpeg_header_error("the frame header is too short"));
        }
        let mut sof = [0u8; 6];
        r.read_exact(&mut sof)
            .map_err(|_| jpeg_header_error("the frame header is cut short"))?;
        let header = JpegHeader {
            precision: sof[0],
            height: u32::from(u16::from_be_bytes([sof[1], sof[2]])),
            width: u32::from(u16::from_be_bytes([sof[3], sof[4]])),
            components: sof[5],
            sof: marker,
        };
        if header.width == 0 || header.height == 0 || header.components == 0 {
            return Err(jpeg_header_error("the frame has no size or no components"));
        }
        return Ok(header);
    }
    Err(jpeg_header_error(
        "too many segments before the frame header",
    ))
}

/// Float sources (EXR, HDR) cannot be written by these encoders. Values are
/// clamped to 0..1 (no tone mapping); `wide` formats keep 16 bits.
fn float_to_int(img: &DynamicImage, wide: bool) -> Cow<'_, DynamicImage> {
    if !matches!(
        img,
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_)
    ) {
        return Cow::Borrowed(img);
    }
    Cow::Owned(match (img.color().has_alpha(), wide) {
        (true, true) => DynamicImage::ImageRgba16(img.to_rgba16()),
        (false, true) => DynamicImage::ImageRgb16(img.to_rgb16()),
        (true, false) => DynamicImage::ImageRgba8(img.to_rgba8()),
        (false, false) => DynamicImage::ImageRgb8(img.to_rgb8()),
    })
}

fn write(img: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, AppError> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, format)
        .map_err(|e| AppError::Execute(format!("Failed to encode output image: {}", e)))?;
    Ok(out.into_inner())
}

/// `write`, carrying the source's EXIF (PNG, lossless WebP) and colour
/// profile (those and TIFF).
fn write_tagged(
    img: &DynamicImage,
    format: ImageFormat,
    options: &ImageOptions,
) -> Result<Vec<u8>, AppError> {
    fn tag(encoder: &mut impl ImageEncoder, options: &ImageOptions) {
        if let Some(exif) = &options.exif {
            let _ = encoder.set_exif_metadata(exif.clone());
        }
        if let Some(icc) = &options.icc {
            let _ = encoder.set_icc_profile(icc.clone());
        }
    }
    let mut out = Cursor::new(Vec::new());
    let written = match format {
        ImageFormat::Png => {
            let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
            tag(&mut encoder, options);
            img.write_with_encoder(encoder)
        }
        ImageFormat::WebP => {
            let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            tag(&mut encoder, options);
            img.write_with_encoder(encoder)
        }
        ImageFormat::Tiff => {
            let mut encoder = image::codecs::tiff::TiffEncoder::new(&mut out);
            tag(&mut encoder, options);
            img.write_with_encoder(encoder)
        }
        _ => return write(img, format),
    };
    written.map_err(|e| AppError::Execute(format!("Failed to encode output image: {}", e)))?;
    Ok(out.into_inner())
}

/// Lossless (the `image` crate) unless lossy is asked for, then libwebp at
/// the requested quality.
fn encode_webp(img: &DynamicImage, options: &ImageOptions) -> Result<Vec<u8>, AppError> {
    let img = float_to_int(img, false);
    if !options.webp_lossy() {
        return write_tagged(&img, ImageFormat::WebP, options);
    }
    let webp = encode_webp_lossy(&img, options.quality)?;
    let (icc, exif) = (options.icc.as_deref(), options.exif.as_deref());
    Ok(webp_add_metadata(
        webp,
        icc,
        exif,
        img.width(),
        img.height(),
    ))
}

/// Adds `ICCP` and `EXIF` chunks to a libwebp file. A simple (`VP8 `) file
/// becomes an extended one: a `VP8X` header first, flagging what follows.
/// Bytes that are not the RIFF layout libwebp writes come back unchanged.
fn webp_add_metadata(
    mut webp: Vec<u8>,
    icc: Option<&[u8]>,
    exif: Option<&[u8]>,
    width: u32,
    height: u32,
) -> Vec<u8> {
    const EXIF_FLAG: u8 = 0x08;
    const ICC_FLAG: u8 = 0x20;
    let added = icc.map_or(0, <[u8]>::len) + exif.map_or(0, <[u8]>::len);
    // The grown file must still fit RIFF's 32-bit size.
    let fits = u32::try_from(webp.len() + added + 64).is_ok();
    if added == 0 || !fits || webp.len() < 30 || &webp[..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
        return webp;
    }
    let flags = icc.map_or(0, |_| ICC_FLAG) | exif.map_or(0, |_| EXIF_FLAG);
    match &webp[12..16] {
        b"VP8X" => webp[20] |= flags,
        b"VP8 " => {
            let mut vp8x = b"VP8X".to_vec();
            vp8x.extend_from_slice(&10u32.to_le_bytes());
            vp8x.extend_from_slice(&[flags, 0, 0, 0]);
            vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
            vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
            webp.splice(12..12, vp8x);
        }
        _ => return webp,
    }
    let chunk = |id: &[u8; 4], data: &[u8]| {
        let mut out = id.to_vec();
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(2), 0);
        out
    };
    // The profile comes right after the 18-byte VP8X chunk, EXIF at the end.
    if let Some(icc) = icc {
        webp.splice(30..30, chunk(b"ICCP", icc));
    }
    if let Some(exif) = exif {
        webp.extend(chunk(b"EXIF", exif));
    }
    let riff_len = (webp.len() - 8) as u32;
    webp[4..8].copy_from_slice(&riff_len.to_le_bytes());
    webp
}

/// Largest width or height a WebP file can hold.
const WEBP_MAX_SIDE: u32 = 16_383;

fn encode_webp_lossy(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, AppError> {
    use std::ffi::c_int;
    let (width, height) = (img.width(), img.height());
    if width == 0 || height == 0 || width > WEBP_MAX_SIDE || height > WEBP_MAX_SIDE {
        return Err(AppError::Execute(format!(
            "WebP holds at most {WEBP_MAX_SIDE} × {WEBP_MAX_SIDE} pixels; this image is {width} × {height}. Resize it first."
        )));
    }
    let failed = || AppError::Execute("Failed to encode WebP output image".into());
    let mut out: *mut u8 = std::ptr::null_mut();
    let (w, h, q) = (width as c_int, height as c_int, f32::from(quality));
    let size = if img.color().has_alpha() {
        let pixels = img.to_rgba8();
        // SAFETY: `pixels` holds `height` rows of `width * 4` bytes and
        // outlives the call; libwebp allocates the output and sets `out`.
        unsafe { libwebp_sys::WebPEncodeRGBA(pixels.as_ptr(), w, h, w * 4, q, &mut out) }
    } else {
        let pixels = img.to_rgb8();
        // SAFETY: as above, with rows of `width * 3` bytes.
        unsafe { libwebp_sys::WebPEncodeRGB(pixels.as_ptr(), w, h, w * 3, q, &mut out) }
    };
    if out.is_null() {
        return Err(failed());
    }
    // SAFETY: libwebp wrote `size` bytes at `out`; they are copied, then the
    // buffer goes back to libwebp's own allocator, once.
    let bytes = (size > 0).then(|| unsafe { std::slice::from_raw_parts(out, size) }.to_vec());
    unsafe { libwebp_sys::WebPFree(out.cast()) };
    bytes.ok_or_else(failed)
}

fn encode_jpg(img: &DynamicImage, options: &ImageOptions) -> Result<Vec<u8>, AppError> {
    let img = float_to_int(img, false);
    let mut out = Cursor::new(Vec::new());
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, options.quality);
    // One APP1 segment holds at most 65,533 bytes, `Exif\0\0` included.
    if let Some(exif) = options.exif.as_ref().filter(|e| e.len() <= 65_527) {
        let _ = encoder.set_exif_metadata(exif.clone());
    }
    if let Some(icc) = &options.icc {
        let _ = encoder.set_icc_profile(icc.clone());
    }
    img.write_with_encoder(encoder)
        .map_err(|e| AppError::Execute(format!("Failed to encode JPEG output image: {}", e)))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod webp_tests {
    use super::*;

    /// A photo-like gradient with noise: lossy pays off on it.
    fn photo(alpha: bool) -> DynamicImage {
        let img = image::RgbaImage::from_fn(96, 64, |x, y| {
            let n = ((x * 7919 + y * 104_729) % 23) as u8;
            image::Rgba([
                (x * 2) as u8 ^ n,
                (y * 3) as u8,
                ((x + y) as u8).wrapping_mul(3),
                if alpha { (x * 2) as u8 } else { 255 },
            ])
        });
        if alpha {
            DynamicImage::ImageRgba8(img)
        } else {
            DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(img).to_rgb8())
        }
    }

    fn lossy(quality: u8) -> ImageOptions {
        ImageOptions {
            quality,
            webp_mode: Some("lossy".into()),
            ..ImageOptions::default()
        }
    }

    fn decode_webp(bytes: &[u8]) -> DynamicImage {
        image::load_from_memory_with_format(bytes, ImageFormat::WebP).expect("a readable WebP")
    }

    #[test]
    fn webp_is_lossless_unless_lossy_is_asked_for() {
        let source = photo(false);
        // Quality alone does not make it lossy: the default stays exact.
        let exact = encode_webp(
            &source,
            &ImageOptions {
                quality: 10,
                ..ImageOptions::default()
            },
        )
        .unwrap();
        assert_eq!(decode_webp(&exact).to_rgb8(), source.to_rgb8());
        let small = encode_webp(&source, &lossy(90)).unwrap();
        assert_ne!(decode_webp(&small).to_rgb8(), source.to_rgb8());
    }

    #[test]
    fn webp_quality_changes_the_size_and_keeps_alpha() {
        for alpha in [false, true] {
            let source = photo(alpha);
            let low = encode_webp(&source, &lossy(10)).unwrap();
            let high = encode_webp(&source, &lossy(95)).unwrap();
            assert!(
                low.len() < high.len(),
                "alpha={alpha}: {} vs {}",
                low.len(),
                high.len()
            );
            let back = decode_webp(&low);
            assert_eq!((back.width(), back.height()), (96, 64));
            assert_eq!(back.color().has_alpha(), alpha);
        }
    }

    #[test]
    fn lossy_webp_refuses_a_side_over_the_format_limit() {
        let wide = DynamicImage::ImageRgb8(image::RgbImage::new(WEBP_MAX_SIDE + 1, 1));
        let err = encode_webp(&wide, &lossy(80)).unwrap_err();
        assert!(err.to_string().contains("16383"), "{err}");
    }
}

#[cfg(test)]
mod jpeg_header_tests {
    use super::*;

    /// A segment: marker, length, body.
    fn seg(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn sof_body(precision: u8, width: u16, height: u16, components: u8) -> Vec<u8> {
        let mut body = vec![precision];
        body.extend_from_slice(&height.to_be_bytes());
        body.extend_from_slice(&width.to_be_bytes());
        body.push(components);
        for id in 1..=components {
            body.extend_from_slice(&[id, 0x11, 0]);
        }
        body
    }

    fn parse(bytes: &[u8]) -> Result<JpegHeader, AppError> {
        read_jpeg_header(&mut Cursor::new(bytes))
    }

    fn file(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for part in parts {
            out.extend_from_slice(part);
        }
        out.extend_from_slice(&seg(0xDA, &[1, 1, 0, 0, 63, 0]));
        out
    }

    #[test]
    fn reads_component_count_precision_and_kind() {
        let cmyk = parse(&file(&[seg(0xC0, &sof_body(8, 8, 4, 4))])).unwrap();
        assert_eq!((cmyk.width, cmyk.height, cmyk.components), (8, 4, 4));
        assert!(!cmyk.embeddable_in_pdf(), "CMYK is decoded");

        let progressive = parse(&file(&[seg(0xC2, &sof_body(8, 30, 20, 3))])).unwrap();
        assert_eq!(progressive.sof, 0xC2);
        assert!(progressive.embeddable_in_pdf());

        let twelve = parse(&file(&[seg(0xC1, &sof_body(12, 30, 20, 3))])).unwrap();
        assert_eq!(twelve.precision, 12);
        assert!(!twelve.embeddable_in_pdf(), "12-bit is decoded");

        let arithmetic = parse(&file(&[seg(0xC9, &sof_body(8, 30, 20, 3))])).unwrap();
        assert!(
            !arithmetic.embeddable_in_pdf(),
            "arithmetic coding is decoded"
        );

        let gray = parse(&file(&[seg(0xC0, &sof_body(8, 5, 6, 1))])).unwrap();
        assert!(gray.embeddable_in_pdf());
    }

    #[test]
    fn skips_large_segments_fill_and_stray_bytes() {
        let app2 = seg(0xE2, &vec![7u8; 35_000]);
        let tables = seg(0xC4, &[0u8; 20]); // DHT is not a frame header
        let mut fill = vec![0xFF, 0xFF, 0xFF];
        fill.extend_from_slice(&seg(0xC0, &sof_body(8, 64, 48, 3))[1..]);
        let stray = vec![0x00, 0x12];
        let header = parse(&file(&[app2.clone(), app2, tables, stray, fill])).unwrap();
        assert_eq!(
            (header.width, header.height, header.components),
            (64, 48, 3)
        );
    }

    #[test]
    fn refuses_files_without_a_whole_frame_header() {
        // No SOF before the scan.
        assert!(parse(&file(&[seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0")])).is_err());
        // SOF cut short by the end of the file.
        assert!(parse(&[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00]).is_err());
        // Zero height (a DNL file), not a JPEG, empty.
        assert!(parse(&file(&[seg(0xC0, &sof_body(8, 8, 0, 3))])).is_err());
        assert!(parse(b"\x89PNG\r\n\x1a\n").is_err());
        assert!(parse(&[]).is_err());
        // A segment length below 2.
        assert!(parse(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01]).is_err());
    }

    /// Agrees with the `image` crate's decoder on what it writes.
    #[test]
    fn matches_the_decoder_on_encoded_jpegs() {
        let rgb = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            33,
            17,
            image::Rgb([9, 99, 199]),
        ));
        let gray = DynamicImage::ImageLuma8(image::GrayImage::from_pixel(7, 70, image::Luma([90])));
        for (img, components) in [(rgb, 3), (gray, 1)] {
            let bytes = encode_jpg(&img, &ImageOptions::default()).unwrap();
            let header = parse(&bytes).unwrap();
            let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&bytes)).unwrap();
            assert_eq!((header.width, header.height), decoder.dimensions());
            assert_eq!(header.components, components);
            assert!(header.embeddable_in_pdf());
        }
    }

    /// A small JPEG followed by a gigabyte: the header is read without
    /// reading the rest.
    #[test]
    fn reads_only_the_head_of_a_huge_file() {
        struct Counting {
            data: Vec<u8>,
            len: u64,
            pos: u64,
            read: u64,
        }
        impl Read for Counting {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let left = self.len.saturating_sub(self.pos);
                let n = (buf.len() as u64).min(left) as usize;
                for (i, b) in buf[..n].iter_mut().enumerate() {
                    *b = self.data.get((self.pos as usize) + i).copied().unwrap_or(0);
                }
                self.pos += n as u64;
                self.read += n as u64;
                Ok(n)
            }
        }
        impl Seek for Counting {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                self.pos = match to {
                    SeekFrom::Start(p) => p,
                    SeekFrom::Current(d) => self.pos.saturating_add_signed(d),
                    SeekFrom::End(d) => self.len.saturating_add_signed(d),
                };
                Ok(self.pos)
            }
        }
        let img = DynamicImage::ImageRgb8(image::RgbImage::new(32, 16));
        let mut data = encode_jpg(&img, &ImageOptions::default()).unwrap();
        // A big APP segment before the frame header is skipped, not read.
        let app = seg(0xED, &vec![1u8; 60_000]);
        data.splice(2..2, app);
        let mut reader = Counting {
            data,
            len: 1 << 30,
            pos: 0,
            read: 0,
        };
        let header = read_jpeg_header(&mut BufReader::with_capacity(512, &mut reader)).unwrap();
        assert_eq!((header.width, header.height), (32, 16));
        assert!(reader.read < 4 * 1024, "read {} bytes", reader.read);
    }
}
