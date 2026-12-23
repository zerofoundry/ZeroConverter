// AVIF input and output: encoding via ravif/rav1e (through the image crate)
// and single-image decoding via avif-parse + pure-Rust rav1d + yuv, bounded
// to one thread per job and checked against the 100 MP pixel budget before
// pixel allocation.
use super::ImageFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::FormatDescriptor;
use crate::handlers::image::options::{self, ImageOptions};
use image::codecs::avif::AvifEncoder;
use image::{
    DynamicImage, ExtendedColorType, GrayImage, ImageBuffer, ImageEncoder, Luma, Rgb, RgbImage,
    Rgba, RgbaImage,
};
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    Dav1dSequenceHeader, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL, DAV1D_MC_BT470BG, DAV1D_MC_BT601,
    DAV1D_MC_BT709, DAV1D_MC_FCC, DAV1D_MC_IDENTITY, DAV1D_MC_SMPTE240, DAV1D_MC_SMPTE_YCGCO,
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    DAV1D_PIXEL_LAYOUT_I444, DAV1D_TRC_HLG, DAV1D_TRC_SMPTE2084,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, Read};
use std::mem::MaybeUninit;
use std::path::Path;
use std::ptr::{self, NonNull};
use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix};

use super::isobmff;

const MAX_COMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

pub static MODULE: ImageFormatModule = ImageFormatModule {
    descriptor: FormatDescriptor {
        id: "avif",
        canonical_extension: "avif",
        aliases: &[],
        can_read: true,
        can_write: true,
    },
    sniff,
    dimensions,
    decode: Some(decode),
    encode: Some(encode),
    options: &[&options::QUALITY],
};

/// Matches single-image (`avif`, `mif1+avif`) and animated (`avis`, `mif1+avis`)
/// ISO BMFF headers so animated files reach `dimensions`/`validate` and get an
/// explicit message instead of "unknown image format".
fn sniff(header: &[u8]) -> bool {
    isobmff::is_avif(header)
}

struct ParsedAvif {
    data: avif_parse::AvifData,
    /// Coded size of the primary item, before `transforms`.
    width: u32,
    height: u32,
    transforms: isobmff::Transforms,
}

fn map_parse_error(err: avif_parse::Error) -> AppError {
    match err {
        avif_parse::Error::Unsupported(msg) => AppError::Validate(msg.to_string()),
        other => AppError::Probe(format!("Malformed AVIF: {other}")),
    }
}

/// Parses the AVIF container and reads the primary item's OBU sequence header
/// without decoding pixel planes.
fn parse_container(path: &Path) -> Result<ParsedAvif, AppError> {
    let file =
        File::open(path).map_err(|e| AppError::Probe(format!("Failed to open AVIF: {e}")))?;
    let len = file
        .metadata()
        .map_err(|e| AppError::Probe(format!("Failed to inspect AVIF: {e}")))?
        .len();
    if len > MAX_COMPRESSED_BYTES {
        return Err(AppError::Probe(format!(
            "AVIF file is larger than {MAX_COMPRESSED_BYTES} bytes"
        )));
    }
    // avif-parse trusts box sizes for its allocations; check them first.
    let mut reader = BufReader::new(file);
    let transforms = isobmff::inspect(&mut reader, len)?;
    let mut reader = with_avif_major_brand(reader.take(len))?;
    let data = avif_parse::read_avif(&mut reader).map_err(map_parse_error)?;
    let meta = data.primary_item_metadata().map_err(map_parse_error)?;
    let width = meta.max_frame_width.get();
    let height = meta.max_frame_height.get();
    if let Some(alpha_meta) = data.alpha_item_metadata().map_err(map_parse_error)? {
        if alpha_meta.max_frame_width.get() != width || alpha_meta.max_frame_height.get() != height
        {
            return Err(AppError::Probe(
                "AVIF alpha channel dimensions do not match primary image".to_string(),
            ));
        }
    }
    // Refuses a crop that does not fit before any pixel is decoded.
    transforms.output_size(width, height)?;
    Ok(ParsedAvif {
        data,
        width,
        height,
        transforms,
    })
}

/// avif-parse refuses any major brand but `avif`. A still AV1 image may be
/// labelled `mif1` there, with `avif` only among its compatible brands or
/// with no brand naming AV1 at all (the HEIC module hands those over after
/// reading the item type). The brand is all that is rewritten: avif-parse
/// reads nothing else from it.
fn with_avif_major_brand<R: Read>(mut reader: R) -> Result<impl Read, AppError> {
    let mut head = Vec::with_capacity(12);
    (&mut reader)
        .take(12)
        .read_to_end(&mut head)
        .map_err(|e| AppError::Probe(format!("Failed to read AVIF: {e}")))?;
    if head.len() == 12 && &head[4..8] == b"ftyp" && matches!(&head[8..12], b"mif1" | b"miaf") {
        head[8..12].copy_from_slice(b"avif");
    }
    Ok(std::io::Cursor::new(head).chain(reader))
}

/// The size of the image as shown: after its crop and rotation.
fn dimensions(path: &Path) -> Result<(u32, u32), AppError> {
    let parsed = parse_container(path)?;
    parsed.transforms.output_size(parsed.width, parsed.height)
}

fn decode(path: &Path) -> Result<DynamicImage, AppError> {
    let mut parsed = parse_container(path)?;
    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(
        parsed.width,
        parsed.height,
    ))?;

    let mut decoder = SingleThreadAv1Decoder::new()?;
    let has_alpha = parsed.data.alpha_item.is_some();
    let premultiplied = parsed.data.premultiplied_alpha;

    let color_pic = decoder.decode_item(&parsed.data.primary_item)?;
    // As in `heic.rs`: no tone mapping to SDR here.
    if seq_hdr(&color_pic).is_some_and(|h| is_hdr_transfer(h.trc)) {
        return Err(AppError::Validate(
            "Unsupported AVIF: HDR images (PQ or HLG) cannot be converted yet; their colours would come out wrong. Save an SDR copy of the photo and convert that.".to_string(),
        ));
    }
    let mut decoded = picture_to_decoded(&color_pic, has_alpha)?;
    drop(color_pic);

    // Alpha is an auxiliary plane: only its luma samples are used, so the
    // matrix its AV1 stream is tagged with does not matter.
    if let Some(alpha_bytes) = parsed.data.alpha_item.take() {
        let alpha_pic = decoder.decode_item(&alpha_bytes)?;
        apply_alpha(&mut decoded, &alpha_pic, premultiplied)?;
    }

    parsed.transforms.apply(decoded.into_dynamic_image()?)
}

fn encode(image: &DynamicImage, options: &ImageOptions) -> Result<Vec<u8>, AppError> {
    if image.width() == 0 || image.height() == 0 {
        return Err(AppError::Execute(
            "AVIF encoder requires positive dimensions".to_string(),
        ));
    }
    // The image crate's encoder accepts RGB8/RGBA8. Preserve alpha by always
    // converting to RGBA8 once; let ravif choose chroma/alpha coding.
    let rgba = image.to_rgba8();
    let mut output = Vec::new();
    // The host already schedules one conversion job per logical processor.
    // Limit the codec to one thread to avoid nesting N jobs x N workers.
    let mut encoder = AvifEncoder::new_with_speed_quality(&mut output, 8, options.quality)
        .with_num_threads(Some(1));
    if let Some(exif) = &options.exif {
        let _ = encoder.set_exif_metadata(exif.clone());
    }
    encoder
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| AppError::Execute(format!("Failed to encode AVIF: {e}")))?;
    Ok(output)
}

// ---------------------------------------------------------------------------
// Single-threaded rav1d wrapper & planar YUV/GBR/Monochrome conversion
// ---------------------------------------------------------------------------

struct SingleThreadAv1Decoder {
    ctx: Option<Dav1dContext>,
}

struct OwnedPicture(Dav1dPicture);

impl Drop for OwnedPicture {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `dav1d_get_picture` or default-zeroed,
        // and `dav1d_picture_unref` is idempotent on default/unreferenced pictures.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.0))) };
    }
}

impl Drop for SingleThreadAv1Decoder {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` was created by `dav1d_open` and is closed once here.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
    }
}

impl SingleThreadAv1Decoder {
    fn new() -> Result<Self, AppError> {
        // SAFETY: `dav1d_default_settings` fully initializes `Dav1dSettings`, and
        // `dav1d_open` initializes `ctx` on zero return.
        unsafe {
            let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            let settings = settings.assume_init_mut();
            // ZeroConverter schedules concurrency across jobs; keep 1 thread per decoder.
            settings.n_threads = 1;
            settings.max_frame_delay = 1;
            settings.apply_grain = 1;
            settings.frame_size_limit = crate::image_limits::MAX_IMAGE_PIXELS as u32;

            let mut ctx = None;
            let res = dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(settings)));
            if res.0 != 0 {
                return Err(AppError::Execute(format!(
                    "Failed to initialize AV1 decoder ({})",
                    res.0.unsigned_abs()
                )));
            }
            Ok(Self { ctx })
        }
    }

    fn decode_item(&mut self, av1_data: &[u8]) -> Result<OwnedPicture, AppError> {
        if av1_data.is_empty() {
            return Err(AppError::Execute(
                "AVIF item bitstream is empty".to_string(),
            ));
        }
        let ctx = self
            .ctx
            .ok_or_else(|| AppError::Execute("AV1 decoder context is closed".to_string()))?;

        // SAFETY: `ctx` is a live `Dav1dContext` owned exclusively by `&mut self`.
        // `Dav1dData` and `Dav1dPicture` buffers are managed through rav1d's
        // create/unref lifecycle on every exit path.
        unsafe {
            let mut data = Dav1dData::default();
            let mut last_pic: Option<OwnedPicture> = None;

            let send_res = (|| -> Result<(), AppError> {
                let buf = dav1d_data_create(Some(NonNull::from(&mut data)), av1_data.len());
                let Some(buf) = NonNull::new(buf) else {
                    return Err(AppError::Execute(
                        "Out of memory allocating AV1 bitstream buffer".to_string(),
                    ));
                };
                ptr::copy_nonoverlapping(av1_data.as_ptr(), buf.as_ptr(), av1_data.len());

                loop {
                    let res = dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data)));
                    if res.0 == 0 {
                        return Ok(());
                    }
                    let mut pending = OwnedPicture(Dav1dPicture::default());
                    let drain = dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pending.0)));
                    if drain.0 != 0 {
                        return Err(AppError::Execute(format!(
                            "Failed to decode AVIF bitstream ({})",
                            res.0.unsigned_abs()
                        )));
                    }
                    last_pic = Some(pending);
                }
            })();

            dav1d_data_unref(Some(NonNull::from(&mut data)));
            send_res?;

            loop {
                let mut pic = OwnedPicture(Dav1dPicture::default());
                let res = dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic.0)));
                if res.0 != 0 {
                    if let Some(final_pic) = last_pic {
                        return Ok(final_pic);
                    }
                    return Err(AppError::Execute(format!(
                        "AVIF bitstream produced no decodable frame ({})",
                        res.0.unsigned_abs()
                    )));
                }
                last_pic = Some(pic);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subsampling {
    Mono,
    Cs420,
    Cs422,
    Cs444,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ColorConversion {
    Gbr,
    YCgCo,
    Matrix(YuvStandardMatrix),
}

enum DecodedPixels {
    Gray8 { w: u32, h: u32, buf: Vec<u8> },
    Rgb8 { w: u32, h: u32, buf: Vec<u8> },
    Rgba8 { w: u32, h: u32, buf: Vec<u8> },
    Gray16 { w: u32, h: u32, buf: Vec<u16> },
    Rgb16 { w: u32, h: u32, buf: Vec<u16> },
    Rgba16 { w: u32, h: u32, buf: Vec<u16> },
}

impl DecodedPixels {
    fn into_dynamic_image(self) -> Result<DynamicImage, AppError> {
        let corrupt = || AppError::Execute("Decoded AVIF buffer size mismatch".to_string());
        Ok(match self {
            Self::Gray8 { w, h, buf } => {
                DynamicImage::ImageLuma8(GrayImage::from_raw(w, h, buf).ok_or_else(corrupt)?)
            }
            Self::Rgb8 { w, h, buf } => {
                DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, buf).ok_or_else(corrupt)?)
            }
            Self::Rgba8 { w, h, buf } => {
                DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, buf).ok_or_else(corrupt)?)
            }
            Self::Gray16 { w, h, buf } => DynamicImage::ImageLuma16(
                ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(w, h, buf).ok_or_else(corrupt)?,
            ),
            Self::Rgb16 { w, h, buf } => DynamicImage::ImageRgb16(
                ImageBuffer::<Rgb<u16>, Vec<u16>>::from_raw(w, h, buf).ok_or_else(corrupt)?,
            ),
            Self::Rgba16 { w, h, buf } => DynamicImage::ImageRgba16(
                ImageBuffer::<Rgba<u16>, Vec<u16>>::from_raw(w, h, buf).ok_or_else(corrupt)?,
            ),
        })
    }
}

fn seq_hdr(pic: &OwnedPicture) -> Option<&Dav1dSequenceHeader> {
    // SAFETY: When `seq_hdr` is `Some(NonNull)`, rav1d keeps it valid for the
    // lifetime of `Dav1dPicture`.
    unsafe { Some(pic.0.seq_hdr?.as_ref()) }
}

fn is_hdr_transfer(transfer: u32) -> bool {
    matches!(transfer, DAV1D_TRC_SMPTE2084 | DAV1D_TRC_HLG)
}

fn picture_range(pic: &OwnedPicture) -> YuvRange {
    match seq_hdr(pic) {
        Some(hdr) if hdr.color_range != 0 => YuvRange::Full,
        _ => YuvRange::Limited,
    }
}

fn matrix_of(pic: &OwnedPicture) -> Option<ColorConversion> {
    Some(match seq_hdr(pic)?.mtrx {
        DAV1D_MC_IDENTITY => ColorConversion::Gbr,
        DAV1D_MC_SMPTE_YCGCO => ColorConversion::YCgCo,
        DAV1D_MC_BT709 => ColorConversion::Matrix(YuvStandardMatrix::Bt709),
        DAV1D_MC_FCC => ColorConversion::Matrix(YuvStandardMatrix::Fcc),
        DAV1D_MC_BT470BG | DAV1D_MC_BT601 => ColorConversion::Matrix(YuvStandardMatrix::Bt601),
        DAV1D_MC_SMPTE240 => ColorConversion::Matrix(YuvStandardMatrix::Smpte240),
        DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => {
            ColorConversion::Matrix(YuvStandardMatrix::Bt2020)
        }
        _ => return None,
    })
}

fn resolve_conversion(pic: &OwnedPicture) -> Result<ColorConversion, AppError> {
    match seq_hdr(pic) {
        None => Ok(ColorConversion::Matrix(YuvStandardMatrix::Bt601)),
        Some(hdr) => matrix_of(pic).ok_or_else(|| {
            // Unspecified (2) defaults to BT.601 like standard AVIF viewers.
            if hdr.mtrx == 2 {
                return AppError::Internal(String::new());
            }
            AppError::Execute(format!(
                "Unsupported AVIF color matrix coefficients ({})",
                hdr.mtrx
            ))
        }),
    }
    .or_else(|e| match e {
        AppError::Internal(_) => Ok(ColorConversion::Matrix(YuvStandardMatrix::Bt601)),
        other => Err(other),
    })
}

fn subsampling_of(pic: &OwnedPicture) -> Result<Subsampling, AppError> {
    match pic.0.p.layout {
        DAV1D_PIXEL_LAYOUT_I400 => Ok(Subsampling::Mono),
        DAV1D_PIXEL_LAYOUT_I420 => Ok(Subsampling::Cs420),
        DAV1D_PIXEL_LAYOUT_I422 => Ok(Subsampling::Cs422),
        DAV1D_PIXEL_LAYOUT_I444 => Ok(Subsampling::Cs444),
        other => Err(AppError::Execute(format!(
            "Unsupported AVIF pixel layout ({other:?})"
        ))),
    }
}

fn plane_dims(w: usize, h: usize, plane: usize, sub: Subsampling) -> (usize, usize) {
    if plane == 0 {
        return (w, h);
    }
    match sub {
        Subsampling::Cs420 => ((w + 1) >> 1, (h + 1) >> 1),
        Subsampling::Cs422 => ((w + 1) >> 1, h),
        Subsampling::Cs444 | Subsampling::Mono => (w, h),
    }
}

/// Borrows an 8-bit plane `(slice, stride_in_bytes)` from `pic`.
fn plane_u8(
    pic: &OwnedPicture,
    plane: usize,
    sub: Subsampling,
) -> Result<(&[u8], usize, usize, usize), AppError> {
    let w =
        usize::try_from(pic.0.p.w).map_err(|_| AppError::Execute("Invalid AVIF width".into()))?;
    let h =
        usize::try_from(pic.0.p.h).map_err(|_| AppError::Execute("Invalid AVIF height".into()))?;
    let (pw, ph) = plane_dims(w, h, plane, sub);
    let ptr =
        pic.0.data[plane].ok_or_else(|| AppError::Execute("Missing AVIF pixel plane".into()))?;
    let stride = usize::try_from(pic.0.stride[usize::from(plane != 0)])
        .map_err(|_| AppError::Execute("Negative AVIF plane stride".into()))?;
    if stride < pw || pw == 0 || ph == 0 {
        return Err(AppError::Execute("Invalid AVIF plane geometry".into()));
    }
    let total = stride
        .checked_mul(ph)
        .ok_or_else(|| AppError::Execute("AVIF plane size overflow".into()))?;
    // SAFETY: rav1d allocates at least `stride * ph` bytes for each active plane
    // and keeps the buffer valid until `OwnedPicture` is dropped.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), total) };
    Ok((bytes, stride, pw, ph))
}

struct Plane16<'a> {
    samples: Cow<'a, [u16]>,
    stride: usize,
    width: usize,
    height: usize,
}

/// Borrows or copies a 10/12-bit plane from `pic`.
fn plane_u16<'a>(
    pic: &'a OwnedPicture,
    plane: usize,
    sub: Subsampling,
) -> Result<Plane16<'a>, AppError> {
    let w =
        usize::try_from(pic.0.p.w).map_err(|_| AppError::Execute("Invalid AVIF width".into()))?;
    let h =
        usize::try_from(pic.0.p.h).map_err(|_| AppError::Execute("Invalid AVIF height".into()))?;
    let (pw, ph) = plane_dims(w, h, plane, sub);
    let ptr =
        pic.0.data[plane].ok_or_else(|| AppError::Execute("Missing AVIF pixel plane".into()))?;
    let stride_bytes = usize::try_from(pic.0.stride[usize::from(plane != 0)])
        .map_err(|_| AppError::Execute("Negative AVIF plane stride".into()))?;
    if !stride_bytes.is_multiple_of(2) {
        return Err(AppError::Execute("Unaligned AVIF 16-bit stride".into()));
    }
    let stride = stride_bytes / 2;
    if stride < pw || pw == 0 || ph == 0 {
        return Err(AppError::Execute("Invalid AVIF plane geometry".into()));
    }
    let total_u16 = stride
        .checked_mul(ph)
        .ok_or_else(|| AppError::Execute("AVIF plane size overflow".into()))?;
    let raw_ptr = ptr.as_ptr().cast::<u8>();
    // SAFETY: `stride_bytes * ph == total_u16 * 2` bytes are valid in `pic`.
    let raw_bytes = unsafe { std::slice::from_raw_parts(raw_ptr, total_u16 * 2) };
    let samples = if (raw_ptr as usize).is_multiple_of(std::mem::align_of::<u16>()) {
        // SAFETY: Alignment was just verified and `total_u16` elements fit in `raw_bytes`.
        Cow::Borrowed(unsafe { std::slice::from_raw_parts(raw_ptr.cast::<u16>(), total_u16) })
    } else {
        Cow::Owned(
            raw_bytes
                .chunks_exact(2)
                .map(|b| u16::from_ne_bytes([b[0], b[1]]))
                .collect(),
        )
    };
    Ok(Plane16 {
        samples,
        stride,
        width: pw,
        height: ph,
    })
}

fn expand_luma16(v: u16, bits: u32, range: YuvRange) -> u16 {
    let (min, span) = match range {
        YuvRange::Full => (0u32, (1u32 << bits) - 1),
        YuvRange::Limited => (16u32 << (bits - 8), 219u32 << (bits - 8)),
    };
    let clamped = u32::from(v).saturating_sub(min).min(span);
    ((clamped * 65_535 + span / 2) / span) as u16
}

fn expand_luma8(v: u8, range: YuvRange) -> u8 {
    match range {
        YuvRange::Full => v,
        YuvRange::Limited => (expand_luma16(u16::from(v), 8, range) >> 8) as u8,
    }
}

fn picture_to_decoded(pic: &OwnedPicture, has_alpha: bool) -> Result<DecodedPixels, AppError> {
    let w = u32::try_from(pic.0.p.w)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::Execute("AVIF frame has invalid width".into()))?;
    let h = u32::try_from(pic.0.p.h)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::Execute("AVIF frame has invalid height".into()))?;
    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(w, h))?;

    let bpc = pic.0.p.bpc;
    let sub = subsampling_of(pic)?;
    let range = picture_range(pic);
    let pixels = (w as usize) * (h as usize);

    if sub == Subsampling::Mono {
        return match bpc {
            8 => {
                let (y, stride, _, _) = plane_u8(pic, 0, sub)?;
                if has_alpha {
                    let mut out = Vec::with_capacity(pixels * 4);
                    for row in 0..(h as usize) {
                        for &lum in &y[row * stride..row * stride + (w as usize)] {
                            let g = expand_luma8(lum, range);
                            out.extend_from_slice(&[g, g, g, 255]);
                        }
                    }
                    Ok(DecodedPixels::Rgba8 { w, h, buf: out })
                } else {
                    let mut out = Vec::with_capacity(pixels);
                    for row in 0..(h as usize) {
                        for &lum in &y[row * stride..row * stride + (w as usize)] {
                            out.push(expand_luma8(lum, range));
                        }
                    }
                    Ok(DecodedPixels::Gray8 { w, h, buf: out })
                }
            }
            10 | 12 => {
                let bits = bpc as u32;
                let y = plane_u16(pic, 0, sub)?;
                if has_alpha {
                    let mut out = Vec::with_capacity(pixels * 4);
                    for row in 0..(h as usize) {
                        for &lum in &y.samples[row * y.stride..row * y.stride + (w as usize)] {
                            let g = expand_luma16(lum, bits, range);
                            out.extend_from_slice(&[g, g, g, 65_535]);
                        }
                    }
                    Ok(DecodedPixels::Rgba16 { w, h, buf: out })
                } else {
                    let mut out = Vec::with_capacity(pixels);
                    for row in 0..(h as usize) {
                        for &lum in &y.samples[row * y.stride..row * y.stride + (w as usize)] {
                            out.push(expand_luma16(lum, bits, range));
                        }
                    }
                    Ok(DecodedPixels::Gray16 { w, h, buf: out })
                }
            }
            other => Err(AppError::Execute(format!(
                "Unsupported AVIF bit depth ({other})"
            ))),
        };
    }

    let conv = resolve_conversion(pic)?;

    match bpc {
        8 => {
            let (y, ys, _, _) = plane_u8(pic, 0, sub)?;
            let (u, us, _, _) = plane_u8(pic, 1, sub)?;
            let (v, vs, _, _) = plane_u8(pic, 2, sub)?;
            let planar = YuvPlanarImage {
                y_plane: y,
                y_stride: ys as u32,
                u_plane: u,
                u_stride: us as u32,
                v_plane: v,
                v_stride: vs as u32,
                width: w,
                height: h,
            };
            let channels = if has_alpha { 4 } else { 3 };
            let mut out = vec![0u8; pixels * channels];
            let dst_stride = w * (channels as u32);
            convert_yuv8(&planar, &mut out, dst_stride, sub, conv, range, has_alpha)?;
            let decoded = if has_alpha {
                DecodedPixels::Rgba8 { w, h, buf: out }
            } else {
                DecodedPixels::Rgb8 { w, h, buf: out }
            };
            Ok(decoded)
        }
        10 | 12 => {
            let bits = bpc as u32;
            let y = plane_u16(pic, 0, sub)?;
            let u = plane_u16(pic, 1, sub)?;
            let v = plane_u16(pic, 2, sub)?;
            let planar = YuvPlanarImage {
                y_plane: y.samples.as_ref(),
                y_stride: y.stride as u32,
                u_plane: u.samples.as_ref(),
                u_stride: u.stride as u32,
                v_plane: v.samples.as_ref(),
                v_stride: v.stride as u32,
                width: w,
                height: h,
            };
            let channels = if has_alpha { 4 } else { 3 };
            let mut out = vec![0u16; pixels * channels];
            let dst_stride = w * (channels as u32);
            convert_yuv16(
                &planar, &mut out, dst_stride, sub, bits, conv, range, has_alpha,
            )?;
            // Scale 10-bit or 12-bit samples into full [0..65535] u16 range.
            let shift = 16 - bits;
            let low_shift = bits - shift;
            for sample in &mut out {
                *sample = (*sample << shift) | (*sample >> low_shift);
            }
            let decoded = if has_alpha {
                DecodedPixels::Rgba16 { w, h, buf: out }
            } else {
                DecodedPixels::Rgb16 { w, h, buf: out }
            };
            Ok(decoded)
        }
        other => Err(AppError::Execute(format!(
            "Unsupported AVIF bit depth ({other})"
        ))),
    }
}

fn convert_yuv8(
    planar: &YuvPlanarImage<'_, u8>,
    dst: &mut [u8],
    dst_stride: u32,
    sub: Subsampling,
    conv: ColorConversion,
    range: YuvRange,
    has_alpha: bool,
) -> Result<(), AppError> {
    let res = match (conv, sub) {
        (ColorConversion::Gbr, Subsampling::Cs444) => {
            if has_alpha {
                yuv::gbr_to_rgba(planar, dst, dst_stride, range)
            } else {
                yuv::gbr_to_rgb(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::Gbr, _) => {
            return Err(AppError::Execute(
                "Unsupported AVIF: identity color matrix with chroma subsampling".into(),
            ))
        }
        (ColorConversion::YCgCo, Subsampling::Cs444) => {
            if has_alpha {
                yuv::ycgco444_to_rgba(planar, dst, dst_stride, range)
            } else {
                yuv::ycgco444_to_rgb(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs422) => {
            if has_alpha {
                yuv::ycgco422_to_rgba(planar, dst, dst_stride, range)
            } else {
                yuv::ycgco422_to_rgb(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs420) => {
            if has_alpha {
                yuv::ycgco420_to_rgba(planar, dst, dst_stride, range)
            } else {
                yuv::ycgco420_to_rgb(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs444) => {
            if has_alpha {
                yuv::yuv444_to_rgba(planar, dst, dst_stride, range, m)
            } else {
                yuv::yuv444_to_rgb(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs422) => {
            if has_alpha {
                yuv::yuv422_to_rgba(planar, dst, dst_stride, range, m)
            } else {
                yuv::yuv422_to_rgb(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs420) => {
            if has_alpha {
                yuv::yuv420_to_rgba(planar, dst, dst_stride, range, m)
            } else {
                yuv::yuv420_to_rgb(planar, dst, dst_stride, range, m)
            }
        }
        (_, Subsampling::Mono) => {
            return Err(AppError::Execute("Unexpected monochrome YUV call".into()))
        }
    };
    res.map_err(|e| AppError::Execute(format!("Failed to convert AVIF YUV planes: {e}")))
}

#[allow(clippy::too_many_arguments)]
fn convert_yuv16(
    planar: &YuvPlanarImage<'_, u16>,
    dst: &mut [u16],
    dst_stride: u32,
    sub: Subsampling,
    bits: u32,
    conv: ColorConversion,
    range: YuvRange,
    has_alpha: bool,
) -> Result<(), AppError> {
    let res = match (conv, sub, bits) {
        (ColorConversion::Gbr, Subsampling::Cs444, 10) => {
            if has_alpha {
                yuv::gb10_to_rgba10(planar, dst, dst_stride, range)
            } else {
                yuv::gb10_to_rgb10(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::Gbr, Subsampling::Cs444, 12) => {
            if has_alpha {
                yuv::gb12_to_rgba12(planar, dst, dst_stride, range)
            } else {
                yuv::gb12_to_rgb12(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::Gbr, _, _) => {
            return Err(AppError::Execute(
                "Unsupported AVIF: identity color matrix with subsampling".into(),
            ))
        }
        (ColorConversion::YCgCo, Subsampling::Cs444, 10) => {
            if has_alpha {
                yuv::icgc410_to_rgba10(planar, dst, dst_stride, range)
            } else {
                yuv::icgc410_to_rgb10(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs422, 10) => {
            if has_alpha {
                yuv::icgc210_to_rgba10(planar, dst, dst_stride, range)
            } else {
                yuv::icgc210_to_rgb10(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs420, 10) => {
            if has_alpha {
                yuv::icgc010_to_rgba10(planar, dst, dst_stride, range)
            } else {
                yuv::icgc010_to_rgb10(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs444, 12) => {
            if has_alpha {
                yuv::icgc412_to_rgba12(planar, dst, dst_stride, range)
            } else {
                yuv::icgc412_to_rgb12(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs422, 12) => {
            if has_alpha {
                yuv::icgc212_to_rgba12(planar, dst, dst_stride, range)
            } else {
                yuv::icgc212_to_rgb12(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::YCgCo, Subsampling::Cs420, 12) => {
            if has_alpha {
                yuv::icgc012_to_rgba12(planar, dst, dst_stride, range)
            } else {
                yuv::icgc012_to_rgb12(planar, dst, dst_stride, range)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs444, 10) => {
            if has_alpha {
                yuv::i410_to_rgba10(planar, dst, dst_stride, range, m)
            } else {
                yuv::i410_to_rgb10(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs444, 12) => {
            if has_alpha {
                yuv::i412_to_rgba12(planar, dst, dst_stride, range, m)
            } else {
                yuv::i412_to_rgb12(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs422, 10) => {
            if has_alpha {
                yuv::i210_to_rgba10(planar, dst, dst_stride, range, m)
            } else {
                yuv::i210_to_rgb10(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs422, 12) => {
            if has_alpha {
                yuv::i212_to_rgba12(planar, dst, dst_stride, range, m)
            } else {
                yuv::i212_to_rgb12(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs420, 10) => {
            if has_alpha {
                yuv::i010_to_rgba10(planar, dst, dst_stride, range, m)
            } else {
                yuv::i010_to_rgb10(planar, dst, dst_stride, range, m)
            }
        }
        (ColorConversion::Matrix(m), Subsampling::Cs420, 12) => {
            if has_alpha {
                yuv::i012_to_rgba12(planar, dst, dst_stride, range, m)
            } else {
                yuv::i012_to_rgb12(planar, dst, dst_stride, range, m)
            }
        }
        _ => {
            return Err(AppError::Execute(
                "Unsupported AVIF high-bit-depth layout".into(),
            ))
        }
    };
    res.map_err(|e| AppError::Execute(format!("Failed to convert 16-bit AVIF YUV planes: {e}")))
}

fn apply_alpha(
    decoded: &mut DecodedPixels,
    alpha_pic: &OwnedPicture,
    premultiplied: bool,
) -> Result<(), AppError> {
    let sub = subsampling_of(alpha_pic)?;
    let range = picture_range(alpha_pic);
    let bpc = alpha_pic.0.p.bpc;

    match (decoded, bpc) {
        (DecodedPixels::Rgba8 { w, h, buf }, 8) => {
            let (y, stride, pw, ph) = plane_u8(alpha_pic, 0, sub)?;
            if pw != (*w as usize) || ph != (*h as usize) {
                return Err(AppError::Execute(
                    "AVIF alpha plane size does not match color plane".into(),
                ));
            }
            let width = *w as usize;
            for row in 0..(*h as usize) {
                let y_row = &y[row * stride..row * stride + width];
                let dst_row = &mut buf[row * width * 4..(row + 1) * width * 4];
                for (lum, px) in y_row.iter().copied().zip(dst_row.chunks_exact_mut(4)) {
                    let a = expand_luma8(lum, range);
                    px[3] = a;
                    if premultiplied && a != 0 && a != 255 {
                        let a16 = u16::from(a);
                        px[0] = ((u16::from(px[0]) * 255) / a16).min(255) as u8;
                        px[1] = ((u16::from(px[1]) * 255) / a16).min(255) as u8;
                        px[2] = ((u16::from(px[2]) * 255) / a16).min(255) as u8;
                    }
                }
            }
            Ok(())
        }
        (DecodedPixels::Rgba8 { w, h, buf }, 10 | 12) => {
            let bits = bpc as u32;
            let y = plane_u16(alpha_pic, 0, sub)?;
            if y.width != (*w as usize) || y.height != (*h as usize) {
                return Err(AppError::Execute(
                    "AVIF alpha plane size does not match color plane".into(),
                ));
            }
            let width = *w as usize;
            for row in 0..(*h as usize) {
                let y_row = &y.samples[row * y.stride..row * y.stride + width];
                let dst_row = &mut buf[row * width * 4..(row + 1) * width * 4];
                for (lum, px) in y_row.iter().copied().zip(dst_row.chunks_exact_mut(4)) {
                    let a = (expand_luma16(lum, bits, range) >> 8) as u8;
                    px[3] = a;
                    if premultiplied && a != 0 && a != 255 {
                        let a16 = u16::from(a);
                        px[0] = ((u16::from(px[0]) * 255) / a16).min(255) as u8;
                        px[1] = ((u16::from(px[1]) * 255) / a16).min(255) as u8;
                        px[2] = ((u16::from(px[2]) * 255) / a16).min(255) as u8;
                    }
                }
            }
            Ok(())
        }
        (DecodedPixels::Rgba16 { w, h, buf }, 8) => {
            let (y, stride, pw, ph) = plane_u8(alpha_pic, 0, sub)?;
            if pw != (*w as usize) || ph != (*h as usize) {
                return Err(AppError::Execute(
                    "AVIF alpha plane size does not match color plane".into(),
                ));
            }
            let width = *w as usize;
            for row in 0..(*h as usize) {
                let y_row = &y[row * stride..row * stride + width];
                let dst_row = &mut buf[row * width * 4..(row + 1) * width * 4];
                for (lum, px) in y_row.iter().copied().zip(dst_row.chunks_exact_mut(4)) {
                    let a = expand_luma16(u16::from(lum), 8, range);
                    px[3] = a;
                    if premultiplied && a != 0 && a != 65_535 {
                        let a32 = u32::from(a);
                        px[0] = ((u32::from(px[0]) * 65_535) / a32).min(65_535) as u16;
                        px[1] = ((u32::from(px[1]) * 65_535) / a32).min(65_535) as u16;
                        px[2] = ((u32::from(px[2]) * 65_535) / a32).min(65_535) as u16;
                    }
                }
            }
            Ok(())
        }
        (DecodedPixels::Rgba16 { w, h, buf }, 10 | 12) => {
            let bits = bpc as u32;
            let y = plane_u16(alpha_pic, 0, sub)?;
            if y.width != (*w as usize) || y.height != (*h as usize) {
                return Err(AppError::Execute(
                    "AVIF alpha plane size does not match color plane".into(),
                ));
            }
            let width = *w as usize;
            for row in 0..(*h as usize) {
                let y_row = &y.samples[row * y.stride..row * y.stride + width];
                let dst_row = &mut buf[row * width * 4..(row + 1) * width * 4];
                for (lum, px) in y_row.iter().copied().zip(dst_row.chunks_exact_mut(4)) {
                    let a = expand_luma16(lum, bits, range);
                    px[3] = a;
                    if premultiplied && a != 0 && a != 65_535 {
                        let a32 = u32::from(a);
                        px[0] = ((u32::from(px[0]) * 65_535) / a32).min(65_535) as u16;
                        px[1] = ((u32::from(px[1]) * 65_535) / a32).min(65_535) as u16;
                        px[2] = ((u32::from(px[2]) * 65_535) / a32).min(65_535) as u16;
                    }
                }
            }
            Ok(())
        }
        _ => Err(AppError::Execute(
            "Unsupported AVIF alpha bit depth or target layout".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::traits::ConverterHandler;
    use crate::conversion::types::{AssetFamily, ConversionRequest, OutputFormat};
    use crate::handlers::image::ImageConverterHandler;

    fn pixels() -> DynamicImage {
        let rgb = image::RgbImage::from_fn(128, 96, |x, y| {
            // Higher-frequency detail provides a stable lossy-quality signal.
            let a = ((x * 17 + y * 43 + (x ^ y) * 13) % 256) as u8;
            let b = ((x * 31 + y * 7 + (x * y) % 251) % 256) as u8;
            image::Rgb([a, b, a.wrapping_add(b)])
        });
        DynamicImage::ImageRgb8(rgb)
    }

    fn request(input: &Path, output: &Path, format: &str) -> ConversionRequest {
        ConversionRequest {
            family: AssetFamily::Image,
            input_path: input.to_string_lossy().to_string(),
            output_path: output.to_string_lossy().to_string(),
            output_root: output.parent().unwrap().to_string_lossy().to_string(),
            output_format: OutputFormat(format.to_string()),
            options: serde_json::to_value(ImageOptions::default()).unwrap(),
        }
    }

    fn is_avif_header(bytes: &[u8]) -> bool {
        bytes.len() >= 16
            && &bytes[4..8] == b"ftyp"
            && bytes[8..].chunks(4).any(|chunk| chunk == b"avif")
    }

    #[test]
    fn only_pq_and_hlg_count_as_hdr() {
        assert!(is_hdr_transfer(16) && is_hdr_transfer(18));
        // BT.709, unspecified, sRGB, BT.2020 (10 bit).
        assert!([1, 2, 13, 14].into_iter().all(|t| !is_hdr_transfer(t)));
    }

    #[test]
    fn writer_produces_avif_signature() {
        let bytes = encode(&pixels(), &ImageOptions::default()).unwrap();
        assert!(is_avif_header(&bytes));
        assert!(sniff(&bytes));
    }

    #[test]
    fn sniffs_avif_and_avis_without_stealing_other_bmff_files() {
        assert!(sniff(b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00"));
        assert!(sniff(b"\x00\x00\x00\x1cftypavis\x00\x00\x00\x00"));
        assert!(!sniff(b"\x00\x00\x00\x20ftypisom"));
        assert!(!sniff(b"\x00\x00\x00\x20ftypM4A "));
        assert!(!sniff(b"\x00\x00\x00\x14ftypqt  "));
        assert!(!sniff(b"ftypavif"));
    }

    #[test]
    fn quality_changes_encoded_size_and_bytes() {
        let img = pixels();
        let low = encode(
            &img,
            &ImageOptions {
                quality: 15,
                ..ImageOptions::default()
            },
        )
        .unwrap();
        let high = encode(
            &img,
            &ImageOptions {
                quality: 95,
                ..ImageOptions::default()
            },
        )
        .unwrap();
        assert!(is_avif_header(&low) && is_avif_header(&high));
        assert_ne!(low, high);
        assert!(
            high.len() > low.len(),
            "high={} low={}",
            high.len(),
            low.len()
        );
    }

    #[test]
    fn avif_is_advertised_as_input_and_output() {
        let handler = ImageConverterHandler;
        let caps = handler.capabilities();
        let avif_cap = caps
            .iter()
            .find(|c| c.input.0 == "avif")
            .expect("AVIF input capability missing");
        for target in ["png", "webp", "jpg", "dds", "ktx2", "pdf"] {
            assert!(
                avif_cap.outputs.iter().any(|o| o.0 == target),
                "AVIF -> {target} missing"
            );
        }
        assert!(caps
            .iter()
            .any(|c| c.input.0 == "png" && c.outputs.iter().any(|o| o.0 == "avif")));
    }

    /// Issue #16: PNG -> AVIF -> PNG and AVIF -> WebP round-trip with alpha preserved.
    #[test]
    fn png_to_avif_to_png_and_webp_preserves_dimensions_and_transparency() {
        let dir = tempfile::tempdir().unwrap();
        let png_in = dir.path().join("in.png");
        let avif_mid = dir.path().join("mid.avif");
        let png_out = dir.path().join("out.png");
        let webp_out = dir.path().join("out.webp");

        let source = RgbaImage::from_fn(32, 24, |x, y| {
            if x < 8 {
                Rgba([0, 0, 0, 0])
            } else if x < 16 {
                Rgba([220, 40, 60, 128])
            } else {
                Rgba([30, 180, (y * 8) as u8, 255])
            }
        });
        source.save(&png_in).unwrap();

        let handler = ImageConverterHandler;
        let to_avif = request(&png_in, &avif_mid, "avif");
        handler.validate(&to_avif).unwrap();
        assert!(handler.execute(&to_avif).unwrap().success);
        assert_eq!(handler.probe(&avif_mid).unwrap().0, "avif");
        assert_eq!(dimensions(&avif_mid).unwrap(), (32, 24));

        let to_png = request(&avif_mid, &png_out, "png");
        handler.validate(&to_png).unwrap();
        assert!(handler.execute(&to_png).unwrap().success);

        let to_webp = request(&avif_mid, &webp_out, "webp");
        handler.validate(&to_webp).unwrap();
        assert!(handler.execute(&to_webp).unwrap().success);

        let decoded = image::open(&png_out).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (32, 24));
        // Transparent region stays transparent; semi-transparent stays mid-alpha; opaque stays opaque.
        assert!(
            decoded.get_pixel(2, 12)[3] <= 5,
            "{:?}",
            decoded.get_pixel(2, 12)
        );
        let mid_alpha = decoded.get_pixel(12, 12)[3];
        assert!((100..=156).contains(&mid_alpha), "mid_alpha={mid_alpha}");
        let opaque = decoded.get_pixel(24, 12);
        assert!(opaque[3] >= 250, "{opaque:?}");
        assert!(opaque[1] > 140 && opaque[0] < 80, "{opaque:?}");
    }

    #[test]
    fn odd_dimensions_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let avif = dir.path().join("odd.avif");
        let out = dir.path().join("odd.png");
        let odd = DynamicImage::ImageRgb8(RgbImage::from_pixel(13, 9, Rgb([40, 120, 210])));
        std::fs::write(&avif, encode(&odd, &ImageOptions::default()).unwrap()).unwrap();

        assert_eq!(dimensions(&avif).unwrap(), (13, 9));
        let handler = ImageConverterHandler;
        let req = request(&avif, &out, "png");
        handler.validate(&req).unwrap();
        assert!(handler.execute(&req).unwrap().success);
        assert_eq!(image::open(&out).unwrap().to_rgb8().dimensions(), (13, 9));
    }

    #[test]
    fn truncated_corrupt_and_animated_avif_are_rejected_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let handler = ImageConverterHandler;

        // Truncated inside ftyp/meta
        let cut = dir.path().join("cut.avif");
        let out = dir.path().join("out.png");
        std::fs::write(&cut, b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00mif1").unwrap();
        assert!(handler.validate(&request(&cut, &out, "png")).is_err());
        assert!(!out.exists());

        // Animated AVIF (`avis` major brand) gets an explicit validation error.
        let avis = dir.path().join("anim.avif");
        std::fs::write(&avis, b"\x00\x00\x00\x18ftypavis\x00\x00\x00\x00avisisom").unwrap();
        let err = handler.validate(&request(&avis, &out, "png")).unwrap_err();
        assert!(
            matches!(&err, AppError::Validate(m) if m.contains("Animated AVIF")),
            "unexpected error: {err:?}"
        );
        assert!(!out.exists());
    }

    /// Minimal AV1 Sequence Header OBU claiming `width x height` (8-bit 4:2:0 still picture),
    /// wrapped in a valid ISOBMFF AVIF container so `dimensions()` checks the pixel budget
    /// before any AV1 frame buffer is allocated.
    fn synthetic_avif_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut bits = Vec::<bool>::new();
        let mut push_bits = |val: u32, count: usize| {
            for shift in (0..count).rev() {
                bits.push(((val >> shift) & 1) != 0);
            }
        };
        push_bits(0, 3); // seq_profile = 0
        push_bits(1, 1); // still_picture = 1
        push_bits(1, 1); // reduced_still_picture_header = 1
        push_bits(0, 5); // seq_level_idx[0] = 0
        push_bits(15, 4); // frame_width_bits_minus_1 = 15 (16-bit width)
        push_bits(15, 4); // frame_height_bits_minus_1 = 15 (16-bit height)
        push_bits(width - 1, 16);
        push_bits(height - 1, 16);
        push_bits(0, 1); // high_bitdepth = 0 (8-bit)
        push_bits(0, 1); // chroma_sample_position = 0
        push_bits(0, 1); // color_description_present_flag = 0
        push_bits(1, 1); // color_range = 1
        push_bits(0, 2); // chroma_sample_position = 0
        push_bits(0, 1); // film_grain_params_present = 0
        bits.push(true); // trailing_one_bit
        while !bits.len().is_multiple_of(8) {
            bits.push(false);
        }
        let payload: Vec<u8> = bits
            .chunks(8)
            .map(|byte| byte.iter().fold(0u8, |acc, &b| (acc << 1) | u8::from(b)))
            .collect();

        // OBU header: obu_type = 1 (OBU_SEQUENCE_HEADER), obu_has_size_field = 1 -> 0x0A
        let mut obu = vec![0x0A, payload.len() as u8];
        obu.extend_from_slice(&payload);
        avif_serialize::serialize_to_vec(&obu, None, width, height, 8)
    }

    #[test]
    fn header_over_pixel_budget_is_rejected_before_decode() {
        let dir = tempfile::tempdir().unwrap();
        let huge = dir.path().join("huge.avif");
        let out = dir.path().join("out.png");
        // 12,000 x 10,000 = 120 MP > 100 MP budget
        std::fs::write(&huge, synthetic_avif_with_dimensions(12_000, 10_000)).unwrap();

        assert_eq!(dimensions(&huge).unwrap(), (12_000, 10_000));
        let err = ImageConverterHandler
            .validate(&request(&huge, &out, "png"))
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Validate(m) if m.contains("exceed safe limit")),
            "unexpected error: {err:?}"
        );
        assert!(!out.exists());
    }

    /// A 76-byte file whose `mdat` header claims `claimed` bytes (64-bit size).
    fn mdat_claiming(claimed: u64) -> Vec<u8> {
        let mut bytes = b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00avifmif1miaf".to_vec();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"mdat");
        bytes.extend_from_slice(&claimed.to_be_bytes());
        bytes.resize(76, 0);
        bytes
    }

    /// avif-parse reserved memory for the size an `mdat` header claimed (4 GiB
    /// or 64 GiB from 76 bytes) and panicked in debug builds.
    #[test]
    fn box_claiming_more_than_the_file_is_rejected_before_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        for claimed in [1u64 << 32, 1u64 << 36] {
            let path = dir.path().join(format!("claim_{claimed}.avif"));
            std::fs::write(&path, mdat_claiming(claimed)).unwrap();
            for err in [
                dimensions(&path).unwrap_err(),
                decode(&path).unwrap_err(),
                ImageConverterHandler
                    .validate(&request(&path, &out, "png"))
                    .unwrap_err(),
            ] {
                assert!(
                    matches!(&err, AppError::Probe(m) if m.contains("`mdat` box claims")),
                    "unexpected error: {err:?}"
                );
            }
            assert!(!out.exists());
        }
    }

    /// The same check holds for boxes inside `meta`: an `iloc` claiming more
    /// than its parent holds is refused before avif-parse sizes a buffer by it.
    #[test]
    fn nested_box_claiming_more_than_its_parent_is_rejected() {
        let mut bytes = encode(&pixels(), &ImageOptions::default()).unwrap();
        let at = bytes
            .windows(4)
            .position(|w| w == b"iloc")
            .expect("encoder writes an iloc box")
            - 4;
        bytes[at..at + 4].copy_from_slice(&0x7FFF_FFF0u32.to_be_bytes());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iloc.avif");
        std::fs::write(&path, &bytes).unwrap();
        let err = dimensions(&path).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("`iloc` box claims")),
            "unexpected error: {err:?}"
        );
    }

    /// A monochrome image with an alpha item, both AV1 streams tagged BT.601
    /// (as libavif writes them). The alpha matrix used to be compared with the
    /// colour one, which monochrome reports as none, and the file was refused.
    #[test]
    fn gray_with_alpha_tagged_bt601_converts_with_its_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("gray.png");
        let input = Path::new("tests/fixtures/gray_alpha_bt601.avif");
        let handler = ImageConverterHandler;
        let req = request(input, &out, "png");
        handler.validate(&req).unwrap();
        assert!(handler.execute(&req).unwrap().success);

        let png = image::open(&out).unwrap().to_rgba8();
        assert_eq!(png.dimensions(), (33, 25));
        // The source alpha ramps 0, 7, 14, ... 224 from left to right.
        for y in [0, 12, 24] {
            for x in [0u32, 8, 16, 32] {
                let px = png.get_pixel(x, y);
                let want = i32::try_from(x * 7).unwrap();
                assert!(
                    (i32::from(px[3]) - want).abs() <= 12,
                    "alpha at ({x},{y}) = {}, want ~{want}",
                    px[3]
                );
                assert!(px[0] == px[1] && px[1] == px[2], "gray stays gray: {px:?}");
            }
        }
    }

    // ── Item transforms (clap / irot / imir) ───────────────────────────────

    fn be_box(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    /// Child boxes of `data` as `(kind, body)`; encoder output uses 32-bit sizes.
    fn split_boxes(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < data.len() {
            let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap();
            out.push((kind, data[at + 8..at + size].to_vec()));
            at += size;
        }
        out
    }

    fn read_be(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0, |acc, &b| (acc << 8) | u64::from(b))
    }

    fn write_be(bytes: &mut [u8], value: u64) {
        let n = bytes.len();
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (value >> (8 * (n - 1 - i))) as u8;
        }
    }

    /// Moves every file offset in an `iloc` body (version 0 or 1) by `delta`.
    fn shift_iloc(body: &mut [u8], delta: u64) {
        let version = body[0];
        let (off_size, len_size) = (usize::from(body[4] >> 4), usize::from(body[4] & 0xF));
        let (base_size, index_size) = (usize::from(body[5] >> 4), usize::from(body[5] & 0xF));
        let count = read_be(&body[6..8]);
        let mut at = 8;
        for _ in 0..count {
            at += 2 + if version == 1 { 2 } else { 0 } + 2; // id, method, data ref
            let base = read_be(&body[at..at + base_size]);
            if base_size > 0 {
                write_be(&mut body[at..at + base_size], base + delta);
            }
            at += base_size;
            let extents = read_be(&body[at..at + 2]);
            at += 2;
            for _ in 0..extents {
                if version == 1 {
                    at += index_size;
                }
                if base_size == 0 {
                    let off = read_be(&body[at..at + off_size]);
                    write_be(&mut body[at..at + off_size], off + delta);
                }
                at += off_size + len_size;
            }
        }
    }

    /// Adds properties to the primary item of an AVIF written by `encode`:
    /// each is `(kind, body, essential)`.
    fn with_properties(avif: &[u8], props: &[(&[u8; 4], Vec<u8>, bool)]) -> Vec<u8> {
        let top = split_boxes(avif);
        let meta = &top.iter().find(|(k, _)| k == b"meta").unwrap().1;
        let old_meta_len = meta.len();
        let kids = split_boxes(&meta[4..]);
        let pitm = &kids.iter().find(|(k, _)| k == b"pitm").unwrap().1;
        let primary = read_be(&pitm[4..6]);

        let mut new_kids = Vec::new();
        for (kind, body) in &kids {
            if kind != b"iprp" {
                new_kids.push((*kind, body.clone()));
                continue;
            }
            let mut iprp = Vec::new();
            let iprp_kids = split_boxes(body);
            let ipco = &iprp_kids.iter().find(|(k, _)| k == b"ipco").unwrap().1;
            let first_new = split_boxes(ipco).len() + 1;
            let mut ipco = ipco.clone();
            for (kind, body, _) in props {
                ipco.extend(be_box(&kind[..], body));
            }
            iprp.extend(be_box(b"ipco", &ipco));
            for (kind, body) in &iprp_kids {
                if kind != b"ipma" {
                    continue;
                }
                let (version, wide) = (body[0], body[3] & 1 == 1);
                let mut ipma = body[..8].to_vec();
                let mut at = 8;
                for _ in 0..read_be(&body[4..8]) {
                    let id_len = if version == 0 { 2 } else { 4 };
                    let id = read_be(&body[at..at + id_len]);
                    let count = usize::from(body[at + id_len]);
                    let assoc_len = count * if wide { 2 } else { 1 };
                    let end = at + id_len + 1 + assoc_len;
                    if id != primary {
                        ipma.extend_from_slice(&body[at..end]);
                    } else {
                        ipma.extend_from_slice(&body[at..at + id_len]);
                        ipma.push(u8::try_from(count + props.len()).unwrap());
                        ipma.extend_from_slice(&body[at + id_len + 1..end]);
                        for (n, (_, _, essential)) in props.iter().enumerate() {
                            let index = u16::try_from(first_new + n).unwrap();
                            if wide {
                                let v = index | if *essential { 0x8000 } else { 0 };
                                ipma.extend_from_slice(&v.to_be_bytes());
                            } else {
                                let v = u8::try_from(index).unwrap()
                                    | if *essential { 0x80 } else { 0 };
                                ipma.push(v);
                            }
                        }
                    }
                    at = end;
                }
                iprp.extend(be_box(b"ipma", &ipma));
            }
            new_kids.push((*kind, iprp));
        }
        let rebuilt_len = 4 + new_kids.iter().map(|(_, b)| b.len() + 8).sum::<usize>();
        let delta = (rebuilt_len - old_meta_len) as u64;
        let mut new_meta = meta[..4].to_vec();
        for (kind, mut body) in new_kids {
            if &kind == b"iloc" {
                shift_iloc(&mut body, delta);
            }
            new_meta.extend(be_box(&kind, &body));
        }
        let mut out = Vec::new();
        for (kind, body) in &top {
            if kind == b"meta" {
                out.extend(be_box(b"meta", &new_meta));
            } else {
                out.extend(be_box(kind, body));
            }
        }
        out
    }

    const RED: [u8; 3] = [230, 20, 20];
    const GREEN: [u8; 3] = [20, 200, 20];
    const BLUE: [u8; 3] = [20, 20, 230];
    const WHITE: [u8; 3] = [240, 240, 240];

    /// 32x16 with a colour per quadrant: red, green over blue, white.
    fn quadrants() -> Vec<u8> {
        let img = RgbImage::from_fn(32, 16, |x, y| {
            Rgb(match (x < 16, y < 8) {
                (true, true) => RED,
                (false, true) => GREEN,
                (true, false) => BLUE,
                (false, false) => WHITE,
            })
        });
        encode(&DynamicImage::ImageRgb8(img), &ImageOptions::default()).unwrap()
    }

    fn clap(width: u32, height: u32, horiz_off: i32, vert_off: i32) -> Vec<u8> {
        [width, 1, height, 1, horiz_off as u32, 1, vert_off as u32, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect()
    }

    /// Decodes `bytes` and checks its size and the colour of each corner
    /// (top-left, top-right, bottom-left, bottom-right).
    fn assert_corners(bytes: &[u8], size: (u32, u32), corners: [[u8; 3]; 4]) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.avif");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(dimensions(&path).unwrap(), size);
        let img = decode(&path).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), size);
        let (w, h) = (size.0 - 2, size.1 - 2);
        for ((x, y), want) in [(1, 1), (w, 1), (1, h), (w, h)].into_iter().zip(corners) {
            let got = img.get_pixel(x, y).0;
            assert!(
                got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 45),
                "pixel ({x},{y}) = {got:?}, want ~{want:?}"
            );
        }
    }

    #[test]
    fn plain_quadrants_decode_as_written() {
        assert_corners(&quadrants(), (32, 16), [RED, GREEN, BLUE, WHITE]);
    }

    /// `irot`, `imir` and `clap` were ignored: the picture came out sideways,
    /// unmirrored or uncropped while the conversion reported success.
    #[test]
    fn rotation_is_applied_anticlockwise() {
        let bytes = with_properties(&quadrants(), &[(b"irot", vec![1], true)]);
        assert_corners(&bytes, (16, 32), [GREEN, WHITE, RED, BLUE]);
        let bytes = with_properties(&quadrants(), &[(b"irot", vec![2], true)]);
        assert_corners(&bytes, (32, 16), [WHITE, BLUE, GREEN, RED]);
    }

    /// `imir` axis 0 swaps top and bottom, axis 1 left and right (ISO/IEC
    /// 23008-12:2022 6.5.12, libavif). They were the other way round: a
    /// Pillow AVIF with Exif orientation 2 came out as orientation 4.
    #[test]
    fn mirror_is_applied_about_either_axis() {
        let bytes = with_properties(&quadrants(), &[(b"imir", vec![0], true)]);
        assert_corners(&bytes, (32, 16), [BLUE, WHITE, RED, GREEN]);
        let bytes = with_properties(&quadrants(), &[(b"imir", vec![1], true)]);
        assert_corners(&bytes, (32, 16), [GREEN, RED, WHITE, BLUE]);
    }

    /// The `irot`/`imir` pairs libavif and Pillow write for the mirrored
    /// Exif orientations.
    #[test]
    fn mirror_with_rotation_matches_exif_orientations() {
        for (orientation, props, size, corners) in [
            (
                2,
                vec![(b"imir", vec![1], true)],
                (32, 16),
                [GREEN, RED, WHITE, BLUE],
            ),
            (
                4,
                vec![(b"imir", vec![0], true)],
                (32, 16),
                [BLUE, WHITE, RED, GREEN],
            ),
            (
                5,
                vec![(b"irot", vec![1], true), (b"imir", vec![0], true)],
                (16, 32),
                [RED, BLUE, GREEN, WHITE],
            ),
            (
                7,
                vec![(b"irot", vec![3], true), (b"imir", vec![0], true)],
                (16, 32),
                [WHITE, GREEN, BLUE, RED],
            ),
        ] {
            let props: Vec<(&[u8; 4], Vec<u8>, bool)> = props;
            eprintln!("Exif orientation {orientation}");
            assert_corners(&with_properties(&quadrants(), &props), size, corners);
        }
    }

    /// avif-parse refuses a major brand other than `avif`; `mif1` with `avif`
    /// among the compatible brands is a still AVIF all the same.
    #[test]
    fn mif1_major_brand_with_avif_compatible_brand_decodes() {
        let mut bytes = quadrants();
        assert_eq!(&bytes[8..12], b"avif");
        // Same length, so no offset moves: major `mif1`, first compatible `avif`.
        bytes[8..12].copy_from_slice(b"mif1");
        bytes[16..20].copy_from_slice(b"avif");
        assert!(sniff(&bytes));
        assert_corners(&bytes, (32, 16), [RED, GREEN, BLUE, WHITE]);
    }

    #[test]
    fn clean_aperture_crops_before_rotating_and_mirroring() {
        // The right half: centre offset (16 - 32) / 2 + 16 = 8.
        let right = clap(16, 16, 8, 0);
        let bytes = with_properties(&quadrants(), &[(b"clap", right.clone(), true)]);
        assert_corners(&bytes, (16, 16), [GREEN, GREEN, WHITE, WHITE]);

        // MIAF order whatever the property order: crop, rotate, then mirror.
        let bytes = with_properties(
            &quadrants(),
            &[
                (b"imir", vec![1], true),
                (b"irot", vec![1], true),
                (b"clap", right, true),
            ],
        );
        assert_corners(&bytes, (16, 16), [WHITE, GREEN, WHITE, GREEN]);
    }

    #[test]
    fn clean_aperture_outside_the_image_or_between_pixels_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        let half_pixel = [33u32, 2, 16, 1, 0, 1, 0, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        for prop in [clap(16, 16, 20, 0), half_pixel] {
            let path = dir.path().join("clap.avif");
            std::fs::write(
                &path,
                with_properties(&quadrants(), &[(b"clap", prop, true)]),
            )
            .unwrap();
            let err = ImageConverterHandler
                .validate(&request(&path, &out, "png"))
                .unwrap_err();
            assert!(
                matches!(&err, AppError::Probe(m) if m.contains("clean-aperture")),
                "unexpected error: {err:?}"
            );
        }
        assert!(!out.exists());
    }

    #[test]
    fn unknown_essential_property_is_refused_and_an_optional_one_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a1op.avif");
        std::fs::write(
            &path,
            with_properties(&quadrants(), &[(b"a1op", vec![0], true)]),
        )
        .unwrap();
        let err = dimensions(&path).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("`a1op`")),
            "unexpected error: {err:?}"
        );

        let optional = with_properties(&quadrants(), &[(b"zzzz", vec![0], false)]);
        assert_corners(&optional, (32, 16), [RED, GREEN, BLUE, WHITE]);
    }

    #[test]
    fn rejects_zero_sized_image_without_panicking() {
        let zero = DynamicImage::ImageRgb8(image::RgbImage::new(0, 0));
        assert!(encode(&zero, &ImageOptions::default()).is_err());
    }

    // Required performance probe, intentionally opt-in because it is expensive.
    // Run with: cargo test avif_4k_ -- --ignored --nocapture
    #[test]
    #[ignore = "4K CPU benchmark; run on target hardware"]
    fn avif_4k_encoding_and_decoding_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("4k.avif");
        let source = image::RgbImage::from_fn(3840, 2160, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8])
        });
        let start_enc = std::time::Instant::now();
        let bytes = encode(&DynamicImage::ImageRgb8(source), &ImageOptions::default()).unwrap();
        let enc_elapsed = start_enc.elapsed();
        std::fs::write(&path, &bytes).unwrap();

        let start_dec = std::time::Instant::now();
        let decoded = decode(&path).unwrap();
        let dec_elapsed = start_dec.elapsed();
        eprintln!(
            "AVIF 3840x2160 (1 thread): encode={enc_elapsed:?} ({} bytes), decode={dec_elapsed:?} ({}x{})",
            bytes.len(),
            decoded.width(),
            decoded.height()
        );
        assert_eq!((decoded.width(), decoded.height()), (3840, 2160));
    }
}
