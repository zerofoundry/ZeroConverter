// HEIC / HEIF / HIF read-only input via pure-Rust `heic-rs`, bounded by
// `isobmff::inspect_heic` and the 100 MP pixel budget before pixel decode.
use super::isobmff;
use super::ImageFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::FormatDescriptor;
use heic_rs::{DecodeOptions, PixelLayout};
use image::{DynamicImage, ImageBuffer, Rgb, RgbImage, Rgba, RgbaImage};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::OnceLock;

const MAX_COMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

pub static MODULE: ImageFormatModule = ImageFormatModule {
    descriptor: FormatDescriptor {
        id: "heic",
        canonical_extension: "heic",
        aliases: &["heif", "hif"],
        can_read: true,
        can_write: false,
    },
    sniff,
    dimensions,
    decode: Some(decode),
    encode: None,
    options: &[],
};

fn map_heic_error(err: heic_rs::Error) -> AppError {
    match err {
        heic_rs::Error::Unsupported(_) | heic_rs::Error::PixelLimit { .. } => {
            AppError::Validate(format!("Unsupported HEIC: {err}"))
        }
        other => AppError::Probe(format!("Malformed HEIC: {other}")),
    }
}

fn read_and_prepass(path: &Path) -> Result<(Vec<u8>, isobmff::HeicContainerInfo), AppError> {
    let file =
        File::open(path).map_err(|e| AppError::Probe(format!("Failed to open HEIC: {e}")))?;
    let len = file
        .metadata()
        .map_err(|e| AppError::Probe(format!("Failed to inspect HEIC: {e}")))?
        .len();
    if len > MAX_COMPRESSED_BYTES {
        return Err(AppError::Probe(format!(
            "HEIC file is larger than {MAX_COMPRESSED_BYTES} bytes"
        )));
    }

    let mut reader = BufReader::new(file);
    let info = isobmff::inspect_heic(&mut reader, len)?;
    if !info.has_meta || info.meta_handler != Some(*b"pict") || !info.has_pitm {
        if info.has_sequence_brand || info.has_moov {
            return Err(AppError::Validate(
                "Animated HEIF image sequences are not supported; provide a still HEIC/HEIF image."
                    .to_string(),
            ));
        }
        return Err(AppError::Probe(
            "Malformed HEIC: missing still-image `meta`/`pict`/`pitm` metadata.".to_string(),
        ));
    }
    if info.grid_tiles.is_some_and(|n| n > isobmff::MAX_GRID_TILES) {
        return Err(AppError::Validate(format!(
            "HEIC grid exceeds maximum allowed {} tiles.",
            isobmff::MAX_GRID_TILES
        )));
    }

    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    reader
        .take(MAX_COMPRESSED_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::Probe(format!("Failed to read HEIC: {e}")))?;
    if bytes.len() as u64 > MAX_COMPRESSED_BYTES {
        return Err(AppError::Probe(format!(
            "HEIC file is larger than {MAX_COMPRESSED_BYTES} bytes"
        )));
    }

    Ok((bytes, info))
}

/// HEIC brands, and plain HEIF (`mif1`) files whose brands name no codec:
/// those are told apart by their item type once the file is read.
fn sniff(header: &[u8]) -> bool {
    matches!(
        isobmff::sniff_ftyp_kind(header),
        Some(isobmff::IsobmffKind::Heic | isobmff::IsobmffKind::GenericHeif)
    )
}

/// What a file read as HEIF holds.
enum Content {
    /// HEVC (or something heic-rs reports on itself): the file's bytes.
    Hevc(Vec<u8>, isobmff::HeicContainerInfo),
    /// AV1 in a plain HEIF container: the AVIF reader takes it.
    Av1,
}

fn read_content(path: &Path) -> Result<Content, AppError> {
    let (bytes, prepass) = read_and_prepass(path)?;
    match isobmff::heif_primary_codec(&bytes) {
        Some(kind) if &kind == b"av01" => Ok(Content::Av1),
        // Derivations heic-rs explains itself (`iovl`), or HEVC.
        Some(kind) if !matches!(&kind, b"hvc1" | b"hev1" | b"grid" | b"iden" | b"iovl") => {
            Err(AppError::Validate(format!(
                "Unsupported HEIF: its image is coded as `{}`, which ZeroConverter cannot decode. Only HEVC (HEIC) and AV1 (AVIF) images in a HEIF file are supported.",
                kind.escape_ascii()
            )))
        }
        _ => Ok(Content::Hevc(bytes, prepass)),
    }
}

/// Refuses what heic-rs would decode into a wrong picture, before any pixel.
fn check_decodable(
    ctx: &heic_rs::context::Context<'_>,
    info: &heic_rs::ImageInfo,
) -> Result<(), AppError> {
    if info.grid.is_some_and(|g| {
        u64::from(g.rows).saturating_mul(u64::from(g.columns)) > isobmff::MAX_GRID_TILES
    }) {
        return Err(AppError::Validate(format!(
            "HEIC grid exceeds maximum allowed {} tiles.",
            isobmff::MAX_GRID_TILES
        )));
    }
    // PQ (16) and HLG (18) need tone mapping to SDR, which is not done here:
    // converted as if SDR, the picture comes out grey and washed out.
    if let Some(nclx) = resolve_nclx(ctx, info.primary_item)? {
        if matches!(nclx.transfer, 16 | 18) {
            return Err(AppError::Validate(
                "Unsupported HEIC: HDR images (PQ or HLG) cannot be converted yet; their colours would come out wrong. Save an SDR copy of the photo and convert that.".to_string(),
            ));
        }
    }
    // heic-rs lays the alpha plane over the picture sample for sample, so a
    // plane of another size would be misplaced.
    if info.has_alpha {
        if let Some(aux) = ctx.alpha_item(info.primary_item).map_err(map_heic_error)? {
            let aux_props = ctx.props(aux).map_err(map_heic_error)?;
            let alpha_size = ctx.coded_size(aux, &aux_props).map_err(map_heic_error)?;
            if alpha_size != (info.coded_width, info.coded_height) {
                return Err(AppError::Probe(
                    "HEIC alpha channel dimensions do not match primary image".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// The primary item's `clap` / `irot` / `imir`, in `ipma` order, with the
/// mirror axis corrected. heic-rs 0.1.5 reads `imir` axis 0 as a left-right
/// swap; ISO/IEC 23008-12:2022 (and libheif, libavif) make it top-bottom.
fn primary_transforms(
    ctx: &heic_rs::context::Context<'_>,
    item: u32,
) -> Result<Vec<heic_rs::Transform>, AppError> {
    use heic_rs::{Mirror, Transform};
    let props = ctx.props(item).map_err(map_heic_error)?;
    Ok(props
        .transforms
        .iter()
        .map(|t| match *t {
            Transform::Mirror(Mirror::LeftRight) => Transform::Mirror(Mirror::TopBottom),
            Transform::Mirror(Mirror::TopBottom) => Transform::Mirror(Mirror::LeftRight),
            other => other,
        })
        .collect())
}

/// How far the picture an HEVC stream codes may differ from the size the
/// file declares: encoders round up to whole coding blocks (64 pixels at
/// most) and trim the rest with the conformance window.
const CODED_SIZE_SLACK: u32 = 64;

/// Width and height in pixels.
type Size = (u32, u32);

/// The decoder allocates for the size in each sequence parameter set, not
/// for the `ispe` the pixel budget was checked against, so a small file can
/// declare a thumbnail and code a 65535 x 16384 picture. Before decoding,
/// check every coded picture the decode would touch: the primary item (or
/// each of its grid tiles) and its alpha item.
fn check_coded_sizes(bytes: &[u8], primary: u32) -> Result<(), AppError> {
    let ctx = heic_rs::context::Context::open(bytes).map_err(map_heic_error)?;
    check_item_coded_size(&ctx, primary)?;
    if let Some(alpha) = ctx.alpha_item(primary).map_err(map_heic_error)? {
        check_item_coded_size(&ctx, alpha)?;
    }
    Ok(())
}

fn check_item_coded_size(ctx: &heic_rs::context::Context<'_>, item: u32) -> Result<(), AppError> {
    let Some((grid, tiles)) = ctx.grid(item).map_err(map_heic_error)? else {
        let props = ctx.props(item).map_err(map_heic_error)?;
        let (_, coded) = coded_picture_size(&props)?;
        return crate::image_limits::check_pixel_budget(
            &crate::image_limits::dimensions_from_pair(coded.0, coded.1),
        );
    };
    // Tiles decode one by one and are all kept until composed.
    let mut tile: Option<(Size, Size)> = None;
    for id in &tiles {
        let props = ctx.props(*id).map_err(map_heic_error)?;
        let size = coded_picture_size(&props)?;
        if *tile.get_or_insert(size) != size {
            return Err(AppError::Probe(
                "Malformed HEIC: its grid tiles are not all the same size.".to_string(),
            ));
        }
    }
    let Some(((tile_w, tile_h), (coded_w, coded_h))) = tile else {
        return Ok(()); // heic-rs refuses a grid without tiles.
    };
    if !grid_axis_fits(grid.columns, tile_w, grid.output_width)
        || !grid_axis_fits(grid.rows, tile_h, grid.output_height)
    {
        return Err(AppError::Probe(format!(
            "Malformed HEIC: its {}x{} grid of {tile_w}x{tile_h} tiles does not match its {}x{} size.",
            grid.columns, grid.rows, grid.output_width, grid.output_height
        )));
    }
    let canvas =
        |n: u32, size: u32| u32::try_from(u64::from(n) * u64::from(size)).unwrap_or(u32::MAX);
    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(
        canvas(grid.columns, coded_w),
        canvas(grid.rows, coded_h),
    ))
}

/// Tiles must cover a grid's output and may run past it by less than one
/// tile, and by no more than the output itself or 512 pixels, whichever is
/// larger: a small grid cannot hide a huge tile.
fn grid_axis_fits(tiles: u32, tile: u32, output: u32) -> bool {
    let canvas = u64::from(tiles) * u64::from(tile);
    let output = u64::from(output);
    canvas >= output && canvas - output < u64::from(tile) && canvas - output <= output.max(512)
}

/// The size a coded item declares (its `ispe`, else what its stream shows
/// after cropping) and the size its stream codes before cropping, which is
/// what the decoder allocates. Every sequence parameter set is checked, as a
/// slice may name any of them.
fn coded_picture_size(props: &heic_rs::props::ItemProps<'_>) -> Result<(Size, Size), AppError> {
    let hvcc = props.hvcc.as_ref().ok_or_else(|| {
        AppError::Probe("Malformed HEIC: an image has no `hvcC` decoder configuration.".to_string())
    })?;
    let unreadable = || {
        AppError::Probe(
            "Malformed HEIC: the picture size in its HEVC stream cannot be read.".to_string(),
        )
    };
    let mut result = None;
    for nal in hvcc.parameter_sets() {
        // NAL type 33 is a sequence parameter set; other layers are ignored
        // by the decoder.
        if nal.len() < 2 || (nal[0] >> 1) & 0x3F != 33 || (((nal[0] & 1) << 5) | (nal[1] >> 3)) != 0
        {
            continue;
        }
        let sps = SpsSize::parse(nal).ok_or_else(unreadable)?;
        // Cross-check against the decoder's own reading of the same bits.
        let info = heic_rs::hevc::probe(&[nal]).map_err(map_heic_error)?;
        if (info.width, info.height) != sps.cropped() {
            return Err(unreadable());
        }
        let declared = props
            .ispe
            .map_or_else(|| sps.cropped(), |ispe| (ispe.width, ispe.height));
        if sps.width.abs_diff(declared.0) > CODED_SIZE_SLACK
            || sps.height.abs_diff(declared.1) > CODED_SIZE_SLACK
        {
            return Err(AppError::Probe(format!(
                "Malformed HEIC: its HEVC stream codes a {}x{} picture where the file declares {}x{}. The file is damaged or was not written correctly.",
                sps.width, sps.height, declared.0, declared.1
            )));
        }
        let size = (declared, (sps.width, sps.height));
        if *result.get_or_insert(size) != size {
            return Err(AppError::Probe(
                "Malformed HEIC: its HEVC stream declares more than one picture size.".to_string(),
            ));
        }
    }
    // Without a sequence parameter set the decoder refuses the item.
    Ok(result.unwrap_or(((0, 0), (0, 0))))
}

/// Picture size fields of an HEVC sequence parameter set (H.265 7.3.2.2).
struct SpsSize {
    width: u32,
    height: u32,
    /// Conformance window: left, right, top, bottom, in luma samples.
    crop: [u64; 4],
}

impl SpsSize {
    fn parse(nal: &[u8]) -> Option<Self> {
        // Drop the two-byte NAL header and the emulation prevention bytes.
        let mut rbsp = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal.get(2..)? {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            rbsp.push(b);
        }
        let mut r = BitReader {
            data: &rbsp,
            pos: 0,
        };
        r.skip(4)?; // sps_video_parameter_set_id
        let sub_layers = r.bits(3)? as usize; // sps_max_sub_layers_minus1
        r.skip(1)?;
        // profile_tier_level(1, sub_layers): general profile and level.
        r.skip(88 + 8)?;
        let mut present = [(false, false); 8];
        for flags in &mut present[..sub_layers] {
            *flags = (r.bits(1)? == 1, r.bits(1)? == 1);
        }
        if sub_layers > 0 {
            r.skip(2 * (8 - sub_layers))?;
        }
        for &(profile, level) in &present[..sub_layers] {
            r.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
        }
        r.ue()?; // sps_seq_parameter_set_id
        let chroma_format_idc = r.ue()?;
        let separate_planes = chroma_format_idc == 3 && r.bits(1)? == 1;
        let width = r.ue()?;
        let height = r.ue()?;
        let (unit_w, unit_h) = match (chroma_format_idc, separate_planes) {
            (1, _) => (2, 2),
            (2, _) => (2, 1),
            _ => (1, 1),
        };
        let mut crop = [0u64; 4];
        if r.bits(1)? == 1 {
            for (slot, unit) in crop.iter_mut().zip([unit_w, unit_w, unit_h, unit_h]) {
                *slot = u64::from(r.ue()?) * unit;
            }
        }
        Some(Self {
            width,
            height,
            crop,
        })
    }

    /// The size left after the conformance window, as heic-rs computes it.
    fn cropped(&self) -> (u32, u32) {
        let [l, r, t, b] = self.crop;
        let trim = |size: u32, a: u64, b: u64| u64::from(size).saturating_sub(a + b).max(1) as u32;
        (trim(self.width, l, r), trim(self.height, t, b))
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(v)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos = self.pos.checked_add(n)?;
        (self.pos <= self.data.len() * 8).then_some(())
    }

    /// Unsigned Exp-Golomb code.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let value = (1u64 << zeros) - 1 + u64::from(self.bits(zeros)?);
        u32::try_from(value).ok()
    }
}

fn dimensions(path: &Path) -> Result<(u32, u32), AppError> {
    let bytes = match read_content(path)? {
        Content::Av1 => return (super::avif::MODULE.dimensions)(path),
        Content::Hevc(bytes, _) => bytes,
    };
    let info = heic_rs::probe(&bytes).map_err(map_heic_error)?;
    let ctx = heic_rs::context::Context::open(&bytes).map_err(map_heic_error)?;
    check_decodable(&ctx, &info)?;
    Ok((info.width, info.height))
}

fn decode(path: &Path) -> Result<DynamicImage, AppError> {
    let (bytes, prepass) = match read_content(path)? {
        Content::Av1 => {
            let avif_decode = super::avif::MODULE
                .decode
                .ok_or_else(|| AppError::Execute("AVIF decoding is not available".to_string()))?;
            return avif_decode(path);
        }
        Content::Hevc(bytes, prepass) => (bytes, prepass),
    };
    let info = heic_rs::probe(&bytes).map_err(map_heic_error)?;
    let ctx = heic_rs::context::Context::open(&bytes).map_err(map_heic_error)?;
    check_decodable(&ctx, &info)?;
    let transforms = primary_transforms(&ctx, info.primary_item)?;

    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(
        info.coded_width,
        info.coded_height,
    ))?;
    crate::image_limits::check_pixel_budget(&crate::image_limits::dimensions_from_pair(
        info.width,
        info.height,
    ))?;
    check_coded_sizes(&bytes, info.primary_item)?;

    let layout = match (info.bit_depth > 8, info.has_alpha) {
        (true, true) => PixelLayout::Rgba16,
        (true, false) => PixelLayout::Rgb16,
        (false, true) => PixelLayout::Rgba8,
        (false, false) => PixelLayout::Rgb8,
    };

    let options = DecodeOptions::default()
        .with_layout(layout)
        .with_max_pixels(Some(crate::image_limits::MAX_IMAGE_PIXELS))
        // Applied below, with the mirror axis corrected.
        .with_transforms(false)
        .with_alpha(info.has_alpha)
        .with_threads(Some(1));

    let decoded = heic_rs::decode(&bytes, &options).map_err(map_heic_error)?;
    let mut decoded =
        heic_rs::transform::apply_all(decoded, &transforms).map_err(map_heic_error)?;
    let convert_p3 = should_convert_display_p3(&bytes, info.primary_item)?;

    let corrupt = || AppError::Execute("Decoded HEIC buffer size mismatch".to_string());
    match layout {
        PixelLayout::Rgb8 => {
            if convert_p3 {
                convert_display_p3_to_srgb_u8(&mut decoded.data, 3);
            }
            let img = RgbImage::from_raw(decoded.width, decoded.height, decoded.data)
                .ok_or_else(corrupt)?;
            Ok(DynamicImage::ImageRgb8(img))
        }
        PixelLayout::Rgba8 => {
            if prepass.premultiplied_alpha {
                unpremultiply_rgba8(&mut decoded.data);
            }
            if convert_p3 {
                convert_display_p3_to_srgb_u8(&mut decoded.data, 4);
            }
            let img = RgbaImage::from_raw(decoded.width, decoded.height, decoded.data)
                .ok_or_else(corrupt)?;
            Ok(DynamicImage::ImageRgba8(img))
        }
        PixelLayout::Rgb16 => {
            let mut samples = bytes_to_native_u16(&decoded.data)?;
            if convert_p3 {
                convert_display_p3_to_srgb_u16(&mut samples, 3);
            }
            let img =
                ImageBuffer::<Rgb<u16>, Vec<u16>>::from_raw(decoded.width, decoded.height, samples)
                    .ok_or_else(corrupt)?;
            Ok(DynamicImage::ImageRgb16(img))
        }
        PixelLayout::Rgba16 => {
            let mut samples = bytes_to_native_u16(&decoded.data)?;
            if prepass.premultiplied_alpha {
                unpremultiply_rgba16(&mut samples);
            }
            if convert_p3 {
                convert_display_p3_to_srgb_u16(&mut samples, 4);
            }
            let img = ImageBuffer::<Rgba<u16>, Vec<u16>>::from_raw(
                decoded.width,
                decoded.height,
                samples,
            )
            .ok_or_else(corrupt)?;
            Ok(DynamicImage::ImageRgba16(img))
        }
        _ => Err(AppError::Execute(
            "Unsupported HEIC pixel layout".to_string(),
        )),
    }
}

/// The primary image's EXIF block (TIFF bytes), if it has one.
pub(crate) fn exif(path: &Path) -> Option<Vec<u8>> {
    let (bytes, _prepass) = read_and_prepass(path).ok()?;
    let ctx = heic_rs::context::Context::open(&bytes).ok()?;
    ctx.exif(ctx.meta.primary)
        .ok()
        .flatten()
        .map(<[u8]>::to_vec)
}

fn bytes_to_native_u16(bytes: &[u8]) -> Result<Vec<u16>, AppError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(AppError::Execute(
            "Decoded 16-bit HEIC buffer has odd byte length".to_string(),
        ));
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
        .collect())
}

fn unpremultiply_rgba8(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        let a = px[3];
        if a != 0 && a != 255 {
            let a16 = u16::from(a);
            px[0] = ((u16::from(px[0]) * 255) / a16).min(255) as u8;
            px[1] = ((u16::from(px[1]) * 255) / a16).min(255) as u8;
            px[2] = ((u16::from(px[2]) * 255) / a16).min(255) as u8;
        }
    }
}

fn unpremultiply_rgba16(samples: &mut [u16]) {
    for px in samples.chunks_exact_mut(4) {
        let a = px[3];
        if a != 0 && a != 65_535 {
            let a32 = u32::from(a);
            px[0] = ((u32::from(px[0]) * 65_535) / a32).min(65_535) as u16;
            px[1] = ((u32::from(px[1]) * 65_535) / a32).min(65_535) as u16;
            px[2] = ((u32::from(px[2]) * 65_535) / a32).min(65_535) as u16;
        }
    }
}

fn resolve_nclx(
    ctx: &heic_rs::context::Context<'_>,
    item: u32,
) -> Result<Option<heic_rs::Nclx>, AppError> {
    if let Some(nclx) = ctx.declared_nclx(item).map_err(map_heic_error)? {
        return Ok(Some(nclx));
    }
    let props = ctx.props(item).map_err(map_heic_error)?;
    if let Some(hvcc) = props.hvcc.as_ref() {
        if let Some(sig) =
            heic_rs::hevc::video_signal(&hvcc.parameter_sets()).map_err(map_heic_error)?
        {
            return Ok(Some(heic_rs::Nclx::from(sig)));
        }
    }
    if let Some((_, tiles)) = ctx.grid(item).map_err(map_heic_error)? {
        if let Some(&first_tile) = tiles.first() {
            let tile_props = ctx.props(first_tile).map_err(map_heic_error)?;
            if let Some(hvcc) = tile_props.hvcc.as_ref() {
                if let Some(sig) =
                    heic_rs::hevc::video_signal(&hvcc.parameter_sets()).map_err(map_heic_error)?
                {
                    return Ok(Some(heic_rs::Nclx::from(sig)));
                }
            }
        }
    }
    Ok(None)
}

fn should_convert_display_p3(bytes: &[u8], primary_item: u32) -> Result<bool, AppError> {
    let ctx = heic_rs::context::Context::open(bytes).map_err(map_heic_error)?;
    if let Some(nclx) = resolve_nclx(&ctx, primary_item)? {
        // Guard HDR transfers (PQ = 16, HLG = 18): never run SDR Display P3 matrix on HDR.
        if matches!(nclx.transfer, 16 | 18) {
            return Ok(false);
        }
        if nclx.primaries == 12 && matches!(nclx.transfer, 1 | 2 | 6 | 13 | 14) {
            return Ok(true);
        }
    }
    if let Some(icc) = ctx.declared_icc(primary_item).map_err(map_heic_error)? {
        if is_display_p3_icc(icc) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_display_p3_icc(icc: &[u8]) -> bool {
    if icc.len() < 132 || &icc[16..20] != b"RGB " {
        return false;
    }
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]);
    let table_bytes = (icc.len() - 132) as u64;
    if u64::from(tag_count).saturating_mul(12) > table_bytes {
        return false;
    }

    let mut rx: Option<f32> = None;
    let mut gx: Option<f32> = None;
    let mut bx: Option<f32> = None;
    let mut desc_p3 = false;

    for i in 0..(tag_count as usize) {
        let rec = &icc[132 + i * 12..132 + (i + 1) * 12];
        let sig = &rec[0..4];
        let offset = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]) as usize;
        let size = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let Some(tag) = offset
            .checked_add(size)
            .and_then(|end| icc.get(offset..end))
        else {
            return false;
        };
        match sig {
            b"rXYZ" | b"gXYZ" | b"bXYZ" => {
                if tag.len() >= 20 && &tag[0..4] == b"XYZ " {
                    let x = i32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as f32 / 65536.0;
                    match sig {
                        b"rXYZ" => rx = Some(x),
                        b"gXYZ" => gx = Some(x),
                        b"bXYZ" => bx = Some(x),
                        _ => {}
                    }
                }
            }
            b"desc" => {
                if icc_desc_contains_display_p3(tag) {
                    desc_p3 = true;
                }
            }
            _ => {}
        }
    }

    if let (Some(r), Some(g), Some(b)) = (rx, gx, bx) {
        return (r - 0.5151).abs() <= 0.01
            && (g - 0.2920).abs() <= 0.01
            && (b - 0.1571).abs() <= 0.01;
    }

    desc_p3
}

fn icc_desc_contains_display_p3(tag: &[u8]) -> bool {
    if tag.len() < 12 {
        return false;
    }
    match &tag[0..4] {
        b"desc" => {
            let ascii_len = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            let Some(raw) = 12usize
                .checked_add(ascii_len)
                .and_then(|end| tag.get(12..end))
            else {
                return false;
            };
            let text = String::from_utf8_lossy(raw);
            text.trim_end_matches('\0')
                .to_ascii_lowercase()
                .contains("display p3")
        }
        b"mluc" => {
            if tag.len() < 16 {
                return false;
            }
            let record_count = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            let record_size = u32::from_be_bytes([tag[12], tag[13], tag[14], tag[15]]) as usize;
            if record_size < 12 {
                return false;
            }
            let table_bytes = (tag.len() - 16) as u64;
            if (record_count as u64).saturating_mul(record_size as u64) > table_bytes {
                return false;
            }
            for i in 0..record_count {
                let rec = 16 + i * record_size;
                let str_len =
                    u32::from_be_bytes([tag[rec + 4], tag[rec + 5], tag[rec + 6], tag[rec + 7]])
                        as usize;
                let str_off =
                    u32::from_be_bytes([tag[rec + 8], tag[rec + 9], tag[rec + 10], tag[rec + 11]])
                        as usize;
                let Some(utf16_bytes) = str_off
                    .checked_add(str_len)
                    .and_then(|end| tag.get(str_off..end))
                else {
                    return false;
                };
                let decoded: String = char::decode_utf16(
                    utf16_bytes
                        .chunks_exact(2)
                        .map(|b| u16::from_be_bytes([b[0], b[1]])),
                )
                .filter_map(Result::ok)
                .collect();
                if decoded.to_ascii_lowercase().contains("display p3") {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

#[inline]
fn srgb_eotf(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact inverse of `srgb_eotf`, used to check the tables below.
#[cfg(test)]
fn srgb_oetf(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn p3_to_srgb_linear(lr: f32, lg: f32, lb: f32) -> (f32, f32, f32) {
    let sr = (1.2249401 * lr - 0.2249401 * lg).clamp(0.0, 1.0);
    let sg = (-0.0420569 * lr + 1.0420569 * lg).clamp(0.0, 1.0);
    let sb = (-0.0196376 * lr - 0.0786361 * lg + 1.0982737 * lb).clamp(0.0, 1.0);
    (sr, sg, sb)
}

/// sRGB transfer tables for one sample depth, so no sample needs `powf`.
struct SrgbTables {
    /// Linear light of every code.
    linear: Vec<f32>,
    /// Linear light halfway (in code space) between each code and the next:
    /// the codes a linear value rounds to are those whose threshold it reaches.
    thresholds: Vec<f32>,
}

impl SrgbTables {
    fn new(max: u16) -> Self {
        let m = f32::from(max);
        Self {
            linear: (0..=max).map(|i| srgb_eotf(f32::from(i) / m)).collect(),
            thresholds: (0..max)
                .map(|i| srgb_eotf((f32::from(i) + 0.5) / m))
                .collect(),
        }
    }

    #[inline]
    fn encode(&self, linear: f32) -> u16 {
        // At most `max` thresholds, so the count fits the depth.
        self.thresholds.partition_point(|&t| t <= linear) as u16
    }
}

fn srgb_tables_u8() -> &'static SrgbTables {
    static TABLES: OnceLock<SrgbTables> = OnceLock::new();
    TABLES.get_or_init(|| SrgbTables::new(255))
}

fn srgb_tables_u16() -> &'static SrgbTables {
    static TABLES: OnceLock<SrgbTables> = OnceLock::new();
    TABLES.get_or_init(|| SrgbTables::new(65_535))
}

fn convert_display_p3_to_srgb_u8(data: &mut [u8], stride: usize) {
    let t = srgb_tables_u8();
    for px in data.chunks_exact_mut(stride) {
        let lr = t.linear[usize::from(px[0])];
        let lg = t.linear[usize::from(px[1])];
        let lb = t.linear[usize::from(px[2])];
        let (sr, sg, sb) = p3_to_srgb_linear(lr, lg, lb);
        px[0] = t.encode(sr) as u8;
        px[1] = t.encode(sg) as u8;
        px[2] = t.encode(sb) as u8;
    }
}

fn convert_display_p3_to_srgb_u16(samples: &mut [u16], stride: usize) {
    let t = srgb_tables_u16();
    for px in samples.chunks_exact_mut(stride) {
        let lr = t.linear[usize::from(px[0])];
        let lg = t.linear[usize::from(px[1])];
        let lb = t.linear[usize::from(px[2])];
        let (sr, sg, sb) = p3_to_srgb_linear(lr, lg, lb);
        px[0] = t.encode(sr);
        px[1] = t.encode(sg);
        px[2] = t.encode(sb);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::conversion::traits::ConverterHandler;
    use crate::conversion::types::{AssetFamily, ConversionRequest, OutputFormat};
    use crate::handlers::image::{options::ImageOptions, ImageConverterHandler};

    // Minimal self-generated 16x16 8-bit 4:2:0 four-quadrant HEVC Annex-B stream
    // (top-left red, top-right green, bottom-left blue, bottom-right white),
    // encoded with FFmpeg libx265. No third-party or copyrighted asset.
    const QUAD16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x3d, 0xa3, 0xaf, 0xe0, 0x7b, 0xba, 0x3d, 0xef, 0xdf, 0xa7, 0xab, 0x1e, 0x96, 0xf5, 0xde,
        0x04, 0x5d, 0x3c, 0xdb, 0xbe, 0x08, 0x14, 0x91, 0x1a, 0x79, 0xe4, 0xc7, 0x18, 0xe7, 0x65,
        0xff, 0x1e, 0x4d, 0x46, 0xe9, 0x79, 0xd5, 0x5c, 0x6d, 0xac, 0x67, 0xb8, 0x96, 0x3f, 0x85,
        0xf6, 0x6d, 0x0e, 0x37, 0xb6, 0x2a, 0x59, 0xb6, 0x29, 0x93, 0xe0,
    ];

    const RED16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x65, 0xc7, 0x5f, 0xe0, 0xd4, 0xff, 0xff, 0x64, 0x5f, 0xb2, 0xf9, 0x40, 0x4c,
    ];

    const GREEN16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x65, 0xc7, 0x5e, 0xc3, 0xff, 0xff, 0x9f, 0x1f, 0xff, 0xf7, 0x0d, 0x3c,
    ];

    const BLUE16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x65, 0xc7, 0x5f, 0xef, 0x1f, 0xaf, 0x5f, 0xf1, 0xf9, 0xff, 0xfd, 0x84, 0xb0,
    ];

    const WHITE16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x66, 0x5e, 0x99, 0xbf, 0x6d, 0x2f, 0xe0,
    ];

    const GRAY16_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x68,
        0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78,
        0x66, 0x5e, 0xa7, 0x1e, 0x3e,
    ];

    const ALPHA16_400_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x04, 0x08, 0x00, 0x00, 0x03,
        0x00, 0x9f, 0xc8, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00, 0x00,
        0x01, 0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9f, 0xc8, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x1e, 0xc2, 0x21, 0x16, 0x59, 0x59, 0xaa, 0xf2, 0xbc, 0x05, 0xb0, 0x20, 0x00,
        0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0x21, 0x00, 0x00, 0x00, 0x01, 0x44, 0x01,
        0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xae, 0x08, 0xf0, 0xa1, 0x5f,
    ];

    const GREEN16_10_420_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x02, 0x20, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x44, 0xd9, 0x65, 0x66, 0xab, 0xca, 0xf0, 0x16,
        0x80, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x0c, 0x84, 0x00, 0x00, 0x00, 0x01,
        0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78, 0x65,
        0xc7, 0x5e, 0xc3, 0xff, 0xff, 0x9f, 0x1f, 0xff, 0xf7, 0x0d, 0x3c,
    ];

    const BLUE16_10_422_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x04, 0x08, 0x00, 0x00, 0x03,
        0x00, 0x9d, 0x08, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00, 0x00,
        0x01, 0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9d, 0x08, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x1e, 0xb0, 0x88, 0x44, 0xd9, 0x65, 0x66, 0xab, 0xca, 0xf0, 0x16, 0x80, 0x80,
        0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x0c, 0x84, 0x00, 0x00, 0x00, 0x01, 0x44, 0x01,
        0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xaf, 0x04, 0x78, 0x66, 0x16, 0x62,
        0xff, 0x78, 0xfd, 0x7a, 0xff, 0x8f, 0xcf, 0xff, 0xec, 0x25, 0x80,
    ];

    const RED16_P3VUI_ANNEXB: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf, 0x01, 0x6a,
        0x18, 0x1a, 0x02, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40,
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01,
        0xaf, 0x04, 0x78, 0x65, 0xc7, 0x5f, 0xe0, 0xd4, 0xff, 0xff, 0x64, 0x5f, 0xb2, 0xf9, 0x40,
        0x4c,
    ];

    /// Minimal self-generated 16x16 HEIC fixture (wrapping `QUAD16_ANNEXB`).
    pub(crate) const HEIC_FIXTURE: &[u8] = &[
        0x00, 0x00, 0x00, 0x14, b'f', b't', b'y', b'p', b'h', b'e', b'i', b'c', 0x00, 0x00, 0x00,
        0x00, b'm', b'i', b'f', b'1', 0x00, 0x00, 0x01, 0x28, b'm', b'e', b't', b'a', 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x21, b'h', b'd', b'l', b'r', 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, b'p', b'i', b'c', b't', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0e, b'p', b'i', b't', b'm', 0x00, 0x00,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x22, b'i', b'i', b'n', b'f', 0x00, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x14, b'i', b'n', b'f', b'e', 0x02, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, b'h', b'v', b'c', b'1', 0x00, 0x00, 0x00, 0x1e, b'i', b'l', b'o',
        b'c', 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x01, 0x44, 0x00, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00, 0xad, b'i', b'p', b'r',
        b'p', 0x00, 0x00, 0x00, 0x90, b'i', b'p', b'c', b'o', 0x00, 0x00, 0x00, 0x14, b'i', b's',
        b'p', b'e', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10, 0x00,
        0x00, 0x00, 0x74, b'h', b'v', b'c', b'C', 0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x1e, 0xf0, 0x00, 0xfc, 0xfd, 0xf8, 0xf8, 0x00, 0x00, 0x0f, 0x03,
        0xa0, 0x00, 0x01, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0xa1,
        0x00, 0x01, 0x00, 0x28, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf,
        0x01, 0x68, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0xa2,
        0x00, 0x01, 0x00, 0x06, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x00, 0x15, b'i',
        b'p', b'm', b'a', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x02, 0x01,
        0x82, 0x00, 0x00, 0x00, 0x49, b'm', b'd', b'a', b't', 0x00, 0x00, 0x00, 0x3d, 0x28, 0x01,
        0xaf, 0x04, 0x78, 0x3d, 0xa3, 0xaf, 0xe0, 0x7b, 0xba, 0x3d, 0xef, 0xdf, 0xa7, 0xab, 0x1e,
        0x96, 0xf5, 0xde, 0x04, 0x5d, 0x3c, 0xdb, 0xbe, 0x08, 0x14, 0x91, 0x1a, 0x79, 0xe4, 0xc7,
        0x18, 0xe7, 0x65, 0xff, 0x1e, 0x4d, 0x46, 0xe9, 0x79, 0xd5, 0x5c, 0x6d, 0xac, 0x67, 0xb8,
        0x96, 0x3f, 0x85, 0xf6, 0x6d, 0x0e, 0x37, 0xb6, 0x2a, 0x59, 0xb6, 0x29, 0x93, 0xe0,
    ];

    fn be_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(8 + body.len())
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut fb = Vec::with_capacity(4 + body.len());
        fb.push(version);
        fb.extend_from_slice(&flags.to_be_bytes()[1..4]);
        fb.extend_from_slice(body);
        be_box(kind, &fb)
    }

    fn ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(major);
        body.extend_from_slice(&0u32.to_be_bytes());
        for brand in compat {
            body.extend_from_slice(*brand);
        }
        be_box(b"ftyp", &body)
    }

    type AnnexbNals<'a> = (Vec<&'a [u8]>, Vec<&'a [u8]>, Vec<&'a [u8]>, Vec<&'a [u8]>);

    fn split_annexb_nals(annexb: &[u8]) -> AnnexbNals<'_> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= annexb.len() {
            if i + 4 <= annexb.len() && annexb[i..i + 4] == [0, 0, 0, 1] {
                starts.push((i, 4));
                i += 4;
            } else if annexb[i..i + 3] == [0, 0, 1] {
                starts.push((i, 3));
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut vps = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        let mut vcl = Vec::new();
        for idx in 0..starts.len() {
            let (pos, sc_len) = starts[idx];
            let end = starts.get(idx + 1).map_or(annexb.len(), |&(p, _)| p);
            let nal = &annexb[pos + sc_len..end];
            let nal_type = (nal[0] >> 1) & 0x3f;
            match nal_type {
                32 => vps.push(nal),
                33 => sps.push(nal),
                34 => pps.push(nal),
                _ => vcl.push(nal),
            }
        }
        (vps, sps, pps, vcl)
    }

    fn build_hvcc(annexb: &[u8], chroma: u8, bit_depth: u8) -> (Vec<u8>, Vec<u8>) {
        let (vps, sps, pps, vcl) = split_annexb_nals(annexb);
        let mut body = vec![
            1, // configurationVersion
            0x01,
            0x60,
            0x00,
            0x00,
            0x00, // profile_space/tier/idc + compat
            0x90,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00, // constraint flags
            30,   // general_level_idc
            0xf0,
            0x00, // min_spatial_segmentation_idc
            0xfc, // parallelismType
            0xfc | (chroma & 0x03),
            0xf8 | ((bit_depth - 8) & 0x07),
            0xf8 | ((bit_depth - 8) & 0x07),
            0x00,
            0x00, // avgFrameRate
            0x0f, // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3 (4 bytes)
            3,    // numOfArrays
        ];
        for (nal_type, nals) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
            body.push(0x80 | nal_type);
            body.extend_from_slice(&(nals.len() as u16).to_be_bytes());
            for n in nals {
                body.extend_from_slice(&(n.len() as u16).to_be_bytes());
                body.extend_from_slice(n);
            }
        }
        let mut item_payload = Vec::new();
        for n in vcl {
            item_payload.extend_from_slice(&(n.len() as u32).to_be_bytes());
            item_payload.extend_from_slice(n);
        }
        (be_box(b"hvcC", &body), item_payload)
    }

    fn build_ispe(w: u32, h: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&w.to_be_bytes());
        body.extend_from_slice(&h.to_be_bytes());
        full_box(b"ispe", 0, 0, &body)
    }

    fn build_colr_nclx(primaries: u16, transfer: u16, matrix: u16, full_range: bool) -> Vec<u8> {
        let mut body = b"nclx".to_vec();
        body.extend_from_slice(&primaries.to_be_bytes());
        body.extend_from_slice(&transfer.to_be_bytes());
        body.extend_from_slice(&matrix.to_be_bytes());
        body.push(if full_range { 0x80 } else { 0x00 });
        be_box(b"colr", &body)
    }

    fn build_colr_prof(icc: &[u8]) -> Vec<u8> {
        let mut body = b"prof".to_vec();
        body.extend_from_slice(icc);
        be_box(b"colr", &body)
    }

    fn build_auxc(urn: &[u8]) -> Vec<u8> {
        let mut body = urn.to_vec();
        body.push(0);
        full_box(b"auxC", 0, 0, &body)
    }

    fn build_hdlr_pict() -> Vec<u8> {
        let mut body = vec![0u8; 4];
        body.extend_from_slice(b"pict");
        body.extend_from_slice(&[0u8; 12]);
        body.push(0);
        full_box(b"hdlr", 0, 0, &body)
    }

    fn build_pitm(id: u16) -> Vec<u8> {
        full_box(b"pitm", 0, 0, &id.to_be_bytes())
    }

    fn build_infe(id: u16, kind: &[u8; 4]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(kind);
        full_box(b"infe", 2, 0, &body)
    }

    fn build_iref_entry(kind: &[u8; 4], from: u16, tos: &[u16]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&from.to_be_bytes());
        body.extend_from_slice(&(tos.len() as u16).to_be_bytes());
        for to in tos {
            body.extend_from_slice(&to.to_be_bytes());
        }
        be_box(kind, &body)
    }

    struct ItemSpec<'a> {
        id: u16,
        kind: [u8; 4],
        payload: Vec<u8>,
        props: Vec<(bool, &'a [u8])>, // (essential, box_bytes)
    }

    fn assemble_heic(
        major: &[u8; 4],
        compat: &[&[u8; 4]],
        primary_id: u16,
        items: &[ItemSpec<'_>],
        iref_entries: &[Vec<u8>],
        extra_ipco_boxes: &[Vec<u8>],
        extra_ipma: &[(u16, Vec<(bool, u8)>)],
    ) -> Vec<u8> {
        let ftyp_bytes = ftyp(major, compat);

        let mut iinf_body = (items.len() as u16).to_be_bytes().to_vec();
        for item in items {
            iinf_body.extend_from_slice(&build_infe(item.id, &item.kind));
        }
        let iinf = full_box(b"iinf", 0, 0, &iinf_body);

        let mut ipco_body = Vec::new();
        let mut ipco_len = 0u8;
        let mut ipma_entries = Vec::new();
        for item in items {
            let mut assocs = Vec::new();
            for (essential, box_bytes) in &item.props {
                ipco_body.extend_from_slice(box_bytes);
                ipco_len += 1;
                assocs.push((*essential, ipco_len));
            }
            if let Some((_, extra)) = extra_ipma.iter().find(|(id, _)| *id == item.id) {
                assocs.extend_from_slice(extra);
            }
            if !assocs.is_empty() {
                ipma_entries.push((item.id, assocs));
            }
        }
        for b in extra_ipco_boxes {
            ipco_body.extend_from_slice(b);
        }
        let ipco = be_box(b"ipco", &ipco_body);

        let mut ipma_body = (ipma_entries.len() as u32).to_be_bytes().to_vec();
        for (id, assocs) in ipma_entries {
            ipma_body.extend_from_slice(&id.to_be_bytes());
            ipma_body.push(assocs.len() as u8);
            for (essential, idx) in assocs {
                ipma_body.push(idx | if essential { 0x80 } else { 0 });
            }
        }
        let ipma = full_box(b"ipma", 0, 0, &ipma_body);

        let mut iprp_body = Vec::new();
        iprp_body.extend_from_slice(&ipco);
        iprp_body.extend_from_slice(&ipma);
        let iprp = be_box(b"iprp", &iprp_body);

        let iref = if iref_entries.is_empty() {
            Vec::new()
        } else {
            let mut body = Vec::new();
            for e in iref_entries {
                body.extend_from_slice(e);
            }
            full_box(b"iref", 0, 0, &body)
        };

        // Compute mdat offset once we know meta length.
        let build_iloc = |offsets: &[(u16, u32, u32)]| -> Vec<u8> {
            let mut body = vec![0x44, 0x00]; // offset_size=4, length_size=4
            body.extend_from_slice(&(offsets.len() as u16).to_be_bytes());
            for &(id, off, len) in offsets {
                body.extend_from_slice(&id.to_be_bytes());
                body.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
                body.extend_from_slice(&1u16.to_be_bytes()); // extent_count
                body.extend_from_slice(&off.to_be_bytes());
                body.extend_from_slice(&len.to_be_bytes());
            }
            full_box(b"iloc", 0, 0, &body)
        };

        let dummy_offsets: Vec<(u16, u32, u32)> = items
            .iter()
            .map(|i| (i.id, 0, i.payload.len() as u32))
            .collect();
        let dummy_iloc = build_iloc(&dummy_offsets);
        let hdlr = build_hdlr_pict();
        let pitm = build_pitm(primary_id);

        let meta_body_len =
            4 + hdlr.len() + pitm.len() + iinf.len() + dummy_iloc.len() + iprp.len() + iref.len();
        let mdat_payload_start = ftyp_bytes.len() + 8 + meta_body_len + 8;

        let mut real_offsets = Vec::new();
        let mut mdat_body = Vec::new();
        for item in items {
            let off = (mdat_payload_start + mdat_body.len()) as u32;
            real_offsets.push((item.id, off, item.payload.len() as u32));
            mdat_body.extend_from_slice(&item.payload);
        }
        let iloc = build_iloc(&real_offsets);

        let mut meta_body = Vec::new();
        meta_body.extend_from_slice(&hdlr);
        meta_body.extend_from_slice(&pitm);
        meta_body.extend_from_slice(&iinf);
        meta_body.extend_from_slice(&iloc);
        meta_body.extend_from_slice(&iprp);
        meta_body.extend_from_slice(&iref);

        let mut out = ftyp_bytes;
        out.extend_from_slice(&full_box(b"meta", 0, 0, &meta_body));
        out.extend_from_slice(&be_box(b"mdat", &mdat_body));
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn build_single_heic(
        annexb: &[u8],
        major: &[u8; 4],
        compat: &[&[u8; 4]],
        w: u32,
        h: u32,
        chroma: u8,
        bit_depth: u8,
        extra_props: &[(bool, Vec<u8>)],
    ) -> Vec<u8> {
        let ispe = build_ispe(w, h);
        let (hvcc, payload) = build_hvcc(annexb, chroma, bit_depth);
        let mut props: Vec<(bool, &[u8])> = vec![(false, &ispe), (true, &hvcc)];
        for (ess, bytes) in extra_props {
            props.push((*ess, bytes.as_slice()));
        }
        let item = ItemSpec {
            id: 1,
            kind: *b"hvc1",
            payload,
            props,
        };
        assemble_heic(major, compat, 1, &[item], &[], &[], &[])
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

    fn make_exif_orientation_6_item() -> Vec<u8> {
        // HEIF Exif header: 4-byte offset (6) + "Exif\0\0" + minimal little-endian TIFF with Orientation=6 (0x0112)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II"); // little-endian
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD entry
        tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        tiff.extend_from_slice(&6u16.to_le_bytes()); // Orientation = 6 (90 CW)
        tiff.extend_from_slice(&0u16.to_le_bytes()); // padding
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

        let mut item = 6u32.to_be_bytes().to_vec();
        item.extend_from_slice(b"Exif\0\0");
        item.extend_from_slice(&tiff);
        item
    }

    fn make_icc_profile(
        xyz: Option<(f32, f32, f32)>,
        desc_text: Option<&str>,
        use_mluc: bool,
    ) -> Vec<u8> {
        let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        if let Some((rx, gx, bx)) = xyz {
            for (sig, x) in [(b"rXYZ", rx), (b"gXYZ", gx), (b"bXYZ", bx)] {
                let mut body = b"XYZ \0\0\0\0".to_vec();
                let fixed = (x * 65536.0).round() as i32;
                body.extend_from_slice(&fixed.to_be_bytes());
                body.extend_from_slice(&0i32.to_be_bytes());
                body.extend_from_slice(&0i32.to_be_bytes());
                tags.push((*sig, body));
            }
        }
        if let Some(text) = desc_text {
            if use_mluc {
                let utf16: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
                let mut body = b"mluc\0\0\0\0".to_vec();
                body.extend_from_slice(&1u32.to_be_bytes()); // record count
                body.extend_from_slice(&12u32.to_be_bytes()); // record size
                body.extend_from_slice(b"enUS");
                body.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
                body.extend_from_slice(&28u32.to_be_bytes()); // string offset from tag start
                body.extend_from_slice(&utf16);
                tags.push((*b"desc", body));
            } else {
                let mut ascii = text.as_bytes().to_vec();
                ascii.push(0);
                let mut body = b"desc\0\0\0\0".to_vec();
                body.extend_from_slice(&(ascii.len() as u32).to_be_bytes());
                body.extend_from_slice(&ascii);
                tags.push((*b"desc", body));
            }
        }

        let mut header = vec![0u8; 128];
        header[16..20].copy_from_slice(b"RGB ");
        header[36..40].copy_from_slice(b"acsp");

        let mut out = header;
        out.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut data_offset = 132 + tags.len() * 12;
        let mut payloads = Vec::new();
        for (sig, body) in tags {
            out.extend_from_slice(&sig);
            out.extend_from_slice(&(data_offset as u32).to_be_bytes());
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data_offset += body.len();
            payloads.extend_from_slice(&body);
        }
        out.extend_from_slice(&payloads);
        let total = (out.len() as u32).to_be_bytes();
        out[0..4].copy_from_slice(&total);
        out
    }

    #[test]
    fn heic_fixture_matches_builder_and_decodes_and_converts_routes() {
        let built = build_single_heic(QUAD16_ANNEXB, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        assert_eq!(HEIC_FIXTURE, built.as_slice());

        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("sample.heic");
        std::fs::write(&input, HEIC_FIXTURE).unwrap();

        assert_eq!(dimensions(&input).unwrap(), (16, 16));
        let img = decode(&input).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (16, 16));
        // Quadrants: TL red, TR green, BL blue, BR white
        assert!(img.get_pixel(3, 3).0[0] > 180 && img.get_pixel(3, 3).0[1] < 60);
        assert!(img.get_pixel(12, 3).0[1] > 160 && img.get_pixel(12, 3).0[0] < 60);
        assert!(img.get_pixel(3, 12).0[2] > 180 && img.get_pixel(3, 12).0[0] < 60);
        assert!(img.get_pixel(12, 12).0.iter().all(|&c| c > 200));

        let handler = ImageConverterHandler;
        assert_eq!(handler.probe(&input).unwrap().0, "heic");
        for ext in ["png", "webp", "jpg", "pdf"] {
            let out = dir.path().join(format!("out.{ext}"));
            let req = request(&input, &out, ext);
            handler.validate(&req).unwrap();
            assert!(handler.execute(&req).unwrap().success);
            assert!(out.exists());
        }
    }

    #[test]
    fn heic_exif_is_carried_into_a_jpg_with_orientation_reset() {
        let ispe = build_ispe(16, 16);
        let (hvcc, payload) = build_hvcc(QUAD16_ANNEXB, 1, 8);
        let items = [
            ItemSpec {
                id: 1,
                kind: *b"hvc1",
                payload,
                props: vec![(false, &ispe), (true, &hvcc)],
            },
            ItemSpec {
                id: 2,
                kind: *b"Exif",
                payload: make_exif_orientation_6_item(),
                props: vec![],
            },
        ];
        let irefs = [build_iref_entry(b"cdsc", 2, &[1])];
        let bytes = assemble_heic(b"heic", &[b"mif1"], 1, &items, &irefs, &[], &[]);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("IMG_0001.heic");
        std::fs::write(&input, &bytes).unwrap();

        let source = exif(&input).expect("the HEIC's EXIF is read");
        assert_eq!(source, make_exif_orientation_6_item()[10..]);

        let output = dir.path().join("IMG_0001.jpg");
        let handler = ImageConverterHandler;
        let req = request(&input, &output, "jpg");
        handler.validate(&req).unwrap();
        assert!(handler.execute(&req).unwrap().success);
        let mut decoder = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(
            std::fs::read(&output).unwrap(),
        ))
        .unwrap();
        let carried = image::ImageDecoder::exif_metadata(&mut decoder)
            .unwrap()
            .expect("the JPG carries the EXIF");
        assert_eq!(carried.len(), source.len());
        assert_eq!(
            image::metadata::Orientation::from_exif_chunk(&carried),
            Some(image::metadata::Orientation::NoTransforms)
        );
    }

    #[test]
    fn heic_is_read_only_across_module_and_capabilities() {
        assert!(MODULE.descriptor.can_read);
        assert!(!MODULE.descriptor.can_write);
        assert!(MODULE.encode.is_none());

        let caps = ImageConverterHandler.capabilities();
        let heic = caps.iter().find(|c| c.input.0 == "heic").unwrap();
        assert!(heic.outputs.iter().any(|o| o.0 == "png"));
        assert!(!caps.iter().any(|c| c.outputs.iter().any(|o| o.0 == "heic")));
    }

    #[test]
    fn tiled_2x2_grid_with_overhang_crop_transforms_and_exif_orientation_6_avoids_double_rotation()
    {
        // 2x2 grid of 16x16 tiles (32x32 coded) with overhang crop to 28x24,
        // then clap to 24x20, irot=1 (90 CCW -> 20x24), imir=0 (top-bottom swap),
        // plus an Exif item declaring Orientation=6 (must NOT double-rotate!).
        let tile_ispe = build_ispe(16, 16);
        let (hvcc_r, pay_r) = build_hvcc(RED16_ANNEXB, 1, 8);
        let (hvcc_g, pay_g) = build_hvcc(GREEN16_ANNEXB, 1, 8);
        let (hvcc_b, pay_b) = build_hvcc(BLUE16_ANNEXB, 1, 8);
        let (hvcc_w, pay_w) = build_hvcc(WHITE16_ANNEXB, 1, 8);

        let grid_ispe = build_ispe(28, 24);
        let clap_body = [24u32, 1, 20, 1, 0, 1, 0, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect::<Vec<_>>();
        let clap = be_box(b"clap", &clap_body);
        let irot = be_box(b"irot", &[1u8]); // 90 CCW -> 20x24
        let imir = be_box(b"imir", &[0u8]); // axis 0: top and bottom swap

        let grid_payload = vec![
            0u8, 1, // version=0, flags=1 (32-bit output dimensions)
            1, 1, // rows_minus_one = 1 (2), cols_minus_one = 1 (2)
            0, 0, 0, 28, // output_width = 28
            0, 0, 0, 24, // output_height = 24
        ];

        // Grid item id=1; tiles ids=2,3,4,5 (TL=red, TR=green, BL=blue, BR=white); Exif id=6
        let items = [
            ItemSpec {
                id: 1,
                kind: *b"grid",
                payload: grid_payload,
                props: vec![
                    (false, &grid_ispe),
                    (true, &clap),
                    (true, &irot),
                    (true, &imir),
                ],
            },
            ItemSpec {
                id: 2,
                kind: *b"hvc1",
                payload: pay_r,
                props: vec![(false, &tile_ispe), (true, &hvcc_r)],
            },
            ItemSpec {
                id: 3,
                kind: *b"hvc1",
                payload: pay_g,
                props: vec![(false, &tile_ispe), (true, &hvcc_g)],
            },
            ItemSpec {
                id: 4,
                kind: *b"hvc1",
                payload: pay_b,
                props: vec![(false, &tile_ispe), (true, &hvcc_b)],
            },
            ItemSpec {
                id: 5,
                kind: *b"hvc1",
                payload: pay_w,
                props: vec![(false, &tile_ispe), (true, &hvcc_w)],
            },
            ItemSpec {
                id: 6,
                kind: *b"Exif",
                payload: make_exif_orientation_6_item(),
                props: vec![],
            },
        ];

        let irefs = [
            build_iref_entry(b"dimg", 1, &[2, 3, 4, 5]),
            build_iref_entry(b"cdsc", 6, &[1]),
        ];

        let heic_bytes = assemble_heic(b"heic", &[b"mif1"], 1, &items, &irefs, &[], &[]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grid_oriented.heic");
        std::fs::write(&path, &heic_bytes).unwrap();

        // Post-transform dimensions: 28x24 -> clap 24x20 -> irot=1 => 20x24
        assert_eq!(dimensions(&path).unwrap(), (20, 24));
        let decoded = decode(&path).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (20, 24));

        // Before transforms: TL=red, TR=green, BL=blue, BR=white.
        // After clap (centered 24x20) + irot=1 (90 CCW): TL=green, TR=white, BL=red, BR=blue.
        // After imir=0 (top and bottom swap): TL=red, TR=blue, BL=green, BR=white.
        assert_eq!(corner_names(&decoded), "RBGW");
    }

    /// Colour of a decoded quadrant pixel: R, G, B, W, or ? for none of them.
    fn colour_name(px: [u8; 3]) -> char {
        let [r, g, b] = px;
        match () {
            _ if px.iter().all(|&c| c > 170) => 'W',
            _ if r > 150 && g < 90 && b < 90 => 'R',
            _ if g > 130 && r < 90 && b < 90 => 'G',
            _ if b > 150 && r < 90 && g < 90 => 'B',
            _ => '?',
        }
    }

    /// Colours of the corners (top-left, top-right, bottom-left, bottom-right),
    /// sampled two pixels in.
    fn corner_names(img: &RgbImage) -> String {
        let (w, h) = img.dimensions();
        [(2, 2), (w - 3, 2), (2, h - 3), (w - 3, h - 3)]
            .iter()
            .map(|&(x, y)| colour_name(img.get_pixel(x, y).0))
            .collect()
    }

    /// Writes `bytes`, checks the reported and decoded size, and returns the
    /// corner colours.
    fn decoded_corners(bytes: &[u8], size: (u32, u32)) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heic");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(dimensions(&path).unwrap(), size);
        let img = decode(&path).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), size);
        corner_names(&img)
    }

    /// `imir` axis 0 swaps top and bottom and axis 1 left and right
    /// (ISO/IEC 23008-12:2022 6.5.12); heic-rs 0.1.5 has them the other way
    /// round. Each case is the `irot`/`imir` pair libavif and Pillow write for
    /// an Exif orientation, on RGBW quadrants.
    #[test]
    fn mirror_axis_and_rotation_match_exif_orientations() {
        assert_eq!(
            decoded_corners(HEIC_FIXTURE, (16, 16)),
            "RGBW",
            "plain quadrants"
        );
        let imir = |axis: u8| (true, be_box(b"imir", &[axis]));
        let irot = |angle: u8| (true, be_box(b"irot", &[angle]));
        for (orientation, props, want) in [
            (2, vec![imir(1)], "GRWB"),
            (4, vec![imir(0)], "BWRG"),
            (5, vec![irot(1), imir(0)], "RBGW"),
            (7, vec![irot(3), imir(0)], "WGBR"),
        ] {
            let bytes = build_single_heic(QUAD16_ANNEXB, b"heic", &[b"mif1"], 16, 16, 1, 8, &props);
            assert_eq!(
                decoded_corners(&bytes, (16, 16)),
                want,
                "Exif orientation {orientation}"
            );
        }
    }

    /// An off-centre crop, then a quarter turn, then a mirror: each applies
    /// to the result of the one before.
    #[test]
    fn off_centre_clean_aperture_then_rotation_then_mirror() {
        // The right half (columns 8..16): centre (16 - 1) / 2 + 4 = 11.5.
        let clap_body = [8u32, 1, 16, 1, 4, 1, 0, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect::<Vec<_>>();
        let clap = (true, be_box(b"clap", &clap_body));
        let only_crop = build_single_heic(
            QUAD16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            std::slice::from_ref(&clap),
        );
        assert_eq!(decoded_corners(&only_crop, (8, 16)), "GGWW");

        // Crop GG/WW, turn anti-clockwise to GW/GW, swap left and right.
        let all = build_single_heic(
            QUAD16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[
                clap,
                (true, be_box(b"irot", &[1])),
                (true, be_box(b"imir", &[1])),
            ],
        );
        assert_eq!(decoded_corners(&all, (16, 8)), "WGWG");
    }

    /// PQ and HLG pictures were converted as if they were SDR and came out
    /// grey and washed out. They are refused until there is a tone map.
    #[test]
    fn pq_and_hlg_hdr_are_refused_with_a_clear_message() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        for trc in [16u16, 18] {
            let bytes = build_single_heic(
                GREEN16_ANNEXB,
                b"heic",
                &[b"mif1"],
                16,
                16,
                1,
                8,
                &[(false, build_colr_nclx(9, trc, 9, false))],
            );
            let path = dir.path().join(format!("hdr{trc}.heic"));
            std::fs::write(&path, &bytes).unwrap();
            for err in [
                dimensions(&path).unwrap_err(),
                decode(&path).unwrap_err(),
                ImageConverterHandler
                    .validate(&request(&path, &out, "png"))
                    .unwrap_err(),
            ] {
                assert!(
                    matches!(&err, AppError::Validate(m) if m.contains("HDR images (PQ or HLG)")),
                    "transfer {trc}: unexpected {err:?}"
                );
            }
        }
        assert!(!out.exists());

        // The same picture tagged SDR (BT.709 transfer) still decodes.
        let sdr = build_single_heic(
            GREEN16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[(false, build_colr_nclx(1, 1, 1, false))],
        );
        let path = dir.path().join("sdr.heic");
        std::fs::write(&path, &sdr).unwrap();
        assert_eq!(
            colour_name(decode(&path).unwrap().to_rgb8().get_pixel(8, 8).0),
            'G'
        );
    }

    /// A 16x16 alpha plane on a 32x32 picture covered a quarter of it.
    #[test]
    fn alpha_plane_of_another_size_is_refused() {
        let tile_ispe = build_ispe(16, 16);
        let grid_ispe = build_ispe(32, 32);
        let aux_alpha = build_auxc(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
        let mut items = vec![ItemSpec {
            id: 1,
            kind: *b"grid",
            payload: vec![0, 0, 1, 1, 0, 32, 0, 32],
            props: vec![(false, &grid_ispe)],
        }];
        let tiles = [RED16_ANNEXB, GREEN16_ANNEXB, BLUE16_ANNEXB, WHITE16_ANNEXB]
            .map(|annexb| build_hvcc(annexb, 1, 8));
        for (n, (hvcc, payload)) in tiles.iter().enumerate() {
            items.push(ItemSpec {
                id: 2 + n as u16,
                kind: *b"hvc1",
                payload: payload.clone(),
                props: vec![(false, &tile_ispe), (true, hvcc)],
            });
        }
        let (hvcc_a, pay_a) = build_hvcc(ALPHA16_400_ANNEXB, 0, 8);
        items.push(ItemSpec {
            id: 6,
            kind: *b"hvc1",
            payload: pay_a,
            props: vec![(false, &tile_ispe), (true, &hvcc_a), (false, &aux_alpha)],
        });
        let bytes = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &items,
            &[
                build_iref_entry(b"dimg", 1, &[2, 3, 4, 5]),
                build_iref_entry(b"auxl", 6, &[1]),
            ],
            &[],
            &[],
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alpha_size.heic");
        std::fs::write(&path, &bytes).unwrap();
        for err in [dimensions(&path).unwrap_err(), decode(&path).unwrap_err()] {
            assert!(
                matches!(&err, AppError::Probe(m) if m.contains("alpha channel dimensions")),
                "unexpected {err:?}"
            );
        }
    }

    /// Plain HEIF files (`mif1`, no codec brand) were "unknown format"; one
    /// holding AV1 could not be read at all.
    #[test]
    fn plain_heif_is_routed_by_its_item_type() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        let handler = ImageConverterHandler;
        let head = |bytes: &[u8]| crate::sniff::sniff(&bytes[..bytes.len().min(512)]);

        // HEVC: decoded here.
        let hevc = build_single_heic(QUAD16_ANNEXB, b"mif1", &[b"miaf"], 16, 16, 1, 8, &[]);
        assert_eq!(head(&hevc), Some("heic"));
        assert_eq!(decoded_corners(&hevc, (16, 16)), "RGBW");

        // AV1: the AVIF reader decodes it.
        let picture = RgbImage::from_fn(32, 16, |x, y| {
            Rgb(match (x < 16, y < 8) {
                (true, true) => [230, 20, 20],
                (false, true) => [20, 200, 20],
                (true, false) => [20, 20, 230],
                (false, false) => [240, 240, 240],
            })
        });
        let mut av1 = (super::super::avif::MODULE.encode.unwrap())(
            &DynamicImage::ImageRgb8(picture),
            &ImageOptions::default(),
        )
        .unwrap();
        // Same length, so no offset moves: major `mif1`, AV1 brands to `miaf`.
        let ftyp_len = u32::from_be_bytes(av1[0..4].try_into().unwrap()) as usize;
        av1[8..12].copy_from_slice(b"mif1");
        for brand in av1[16..ftyp_len].chunks_exact_mut(4) {
            if matches!(&*brand, b"avif" | b"avis" | b"MA1B" | b"MA1A") {
                brand.copy_from_slice(b"miaf");
            }
        }
        assert_eq!(
            isobmff::sniff_ftyp_kind(&av1),
            Some(isobmff::IsobmffKind::GenericHeif)
        );
        assert_eq!(head(&av1), Some("avif"));
        let av1_path = dir.path().join("av1.heif");
        std::fs::write(&av1_path, &av1).unwrap();
        assert_eq!(dimensions(&av1_path).unwrap(), (32, 16));
        let img = crate::handlers::image::formats::decode_file(&av1_path)
            .unwrap()
            .to_rgb8();
        assert_eq!(corner_names(&img), "RGBW");
        handler.validate(&request(&av1_path, &out, "png")).unwrap();

        // Any other codec: said so, not "unknown format".
        let ispe = build_ispe(16, 16);
        let jpeg = assemble_heic(
            b"mif1",
            &[b"miaf"],
            1,
            &[ItemSpec {
                id: 1,
                kind: *b"jpeg",
                payload: vec![0xFF, 0xD8, 0xFF, 0xD9],
                props: vec![(false, &ispe)],
            }],
            &[],
            &[],
            &[],
        );
        assert_eq!(head(&jpeg), None);
        let jpeg_path = dir.path().join("jpeg.heif");
        std::fs::write(&jpeg_path, &jpeg).unwrap();
        assert_eq!(handler.probe(&jpeg_path).unwrap().0, "heic");
        for err in [
            dimensions(&jpeg_path).unwrap_err(),
            decode(&jpeg_path).unwrap_err(),
            handler
                .validate(&request(&jpeg_path, &out, "png"))
                .unwrap_err(),
        ] {
            assert!(
                matches!(&err, AppError::Validate(m) if m.contains("coded as `jpeg`")),
                "unexpected {err:?}"
            );
        }
        assert!(!out.exists());
    }

    #[test]
    fn srgb_tables_round_like_the_transfer_function() {
        for (tables, max) in [(srgb_tables_u8(), 255.0f32), (srgb_tables_u16(), 65_535.0)] {
            for i in 0..=4096u32 {
                let linear = (i as f32 / 4096.0).powi(3);
                let exact = (srgb_oetf(linear) * max).round();
                let got = f32::from(tables.encode(linear));
                assert!((got - exact).abs() <= 1.0, "{linear}: {got} vs {exact}");
            }
            assert_eq!(f32::from(tables.encode(0.0)), 0.0);
            assert_eq!(f32::from(tables.encode(1.0)), max);
        }
    }

    #[test]
    fn alpha_400_with_prem_unpremultiplies_and_ignores_hdrgainmap() {
        // Color item 1: premultiplied 50% red (coded ~115, 10, 10) with 50% alpha (128).
        // After unpremultiplication: R ≈ 230, A ≈ 128.
        // Also attach an auxiliary hdrgainmap item (must be ignored).
        let ispe = build_ispe(16, 16);
        let (hvcc_c, pay_c) = build_hvcc(RED16_ANNEXB, 1, 8);
        let (hvcc_a, pay_a) = build_hvcc(ALPHA16_400_ANNEXB, 0, 8);
        let (hvcc_g, pay_g) = build_hvcc(ALPHA16_400_ANNEXB, 0, 8);
        let aux_alpha = build_auxc(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
        let aux_gain = build_auxc(b"urn:com:apple:photo:2020:aux:hdrgainmap");

        let items = [
            ItemSpec {
                id: 1,
                kind: *b"hvc1",
                payload: pay_c,
                props: vec![(false, &ispe), (true, &hvcc_c)],
            },
            ItemSpec {
                id: 2,
                kind: *b"hvc1",
                payload: pay_a,
                props: vec![(false, &ispe), (true, &hvcc_a), (false, &aux_alpha)],
            },
            ItemSpec {
                id: 3,
                kind: *b"hvc1",
                payload: pay_g,
                props: vec![(false, &ispe), (true, &hvcc_g), (false, &aux_gain)],
            },
        ];

        // Straight alpha (no `prem`)
        let straight_bytes = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &items,
            &[
                build_iref_entry(b"auxl", 2, &[1]),
                build_iref_entry(b"auxl", 3, &[1]),
            ],
            &[],
            &[],
        );

        // Premultiplied alpha (`prem` from primary item 1 -> alpha item 2)
        let prem_bytes = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &items,
            &[
                build_iref_entry(b"auxl", 2, &[1]),
                build_iref_entry(b"auxl", 3, &[1]),
                build_iref_entry(b"prem", 1, &[2]),
            ],
            &[],
            &[],
        );

        let dir = tempfile::tempdir().unwrap();
        let straight_path = dir.path().join("straight.heic");
        let prem_path = dir.path().join("prem.heic");
        std::fs::write(&straight_path, &straight_bytes).unwrap();
        std::fs::write(&prem_path, &prem_bytes).unwrap();

        let straight = decode(&straight_path).unwrap().into_rgba8();
        let unprem = decode(&prem_path).unwrap().into_rgba8();

        let sp = straight.get_pixel(8, 8).0;
        let up = unprem.get_pixel(8, 8).0;
        assert!((110..=145).contains(&sp[3]), "alpha={}", sp[3]);
        assert!((110..=145).contains(&up[3]), "alpha={}", up[3]);
        // Unpremultiplying a ~230 red pixel with ~128 alpha saturates/boosts R to 255
        assert!(
            up[0] > sp[0],
            "unprem R={} should exceed straight R={}",
            up[0],
            sp[0]
        );
    }

    #[test]
    fn ten_bit_420_heix_and_ten_bit_422_hif_decode_to_rgb16() {
        let heix_bytes = build_single_heic(
            GREEN16_10_420_ANNEXB,
            b"heix",
            &[b"mif1"],
            16,
            16,
            1,
            10,
            &[],
        );
        let hif_bytes = build_single_heic(
            BLUE16_10_422_ANNEXB,
            b"mif1",
            &[b"heix"],
            16,
            16,
            2,
            10,
            &[],
        );

        let dir = tempfile::tempdir().unwrap();
        let heix_path = dir.path().join("sample10.heic");
        let hif_path = dir.path().join("camera10.hif");
        std::fs::write(&heix_path, &heix_bytes).unwrap();
        std::fs::write(&hif_path, &hif_bytes).unwrap();

        let handler = ImageConverterHandler;
        assert_eq!(handler.probe(&heix_path).unwrap().0, "heic");
        assert_eq!(handler.probe(&hif_path).unwrap().0, "heic");

        let img_420 = decode(&heix_path).unwrap();
        match &img_420 {
            DynamicImage::ImageRgb16(buf) => {
                assert_eq!(buf.dimensions(), (16, 16));
                let px = buf.get_pixel(8, 8).0;
                assert!(
                    px[1] > 40_000 && px[0] < 15_000,
                    "10-bit 4:2:0 green={px:?}"
                );
            }
            other => panic!("expected Rgb16 for 10-bit 4:2:0, got {:?}", other.color()),
        }

        let img_422 = decode(&hif_path).unwrap();
        match &img_422 {
            DynamicImage::ImageRgb16(buf) => {
                assert_eq!(buf.dimensions(), (16, 16));
                let px = buf.get_pixel(8, 8).0;
                assert!(px[2] > 40_000 && px[0] < 15_000, "10-bit 4:2:2 blue={px:?}");
            }
            other => panic!(
                "expected Rgb16 for 10-bit 4:2:2 .hif, got {:?}",
                other.color()
            ),
        }
    }

    #[test]
    fn display_p3_nclx_icc_vui_and_hdr_guard_behave_as_specified() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Untagged vs nclx primaries=12 (Display P3) on green (#14C814) -> red/green shift
        let untagged = build_single_heic(GREEN16_ANNEXB, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        let p3_nclx = build_single_heic(
            GREEN16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[(false, build_colr_nclx(12, 13, 2, false))],
        );

        let untagged_path = dir.path().join("untagged.heic");
        let p3_nclx_path = dir.path().join("p3_nclx.heic");
        std::fs::write(&untagged_path, &untagged).unwrap();
        std::fs::write(&p3_nclx_path, &p3_nclx).unwrap();

        let u_px = decode(&untagged_path).unwrap().to_rgb8().get_pixel(8, 8).0;
        let p3_px = decode(&p3_nclx_path).unwrap().to_rgb8().get_pixel(8, 8).0;
        // Display P3 -> sRGB converts P3 green by subtracting red from green and adding negative red clamped to 0,
        // wait: row 1 is `1.2249 * lr - 0.2249 * lg` (reduces R), row 2 is `-0.0420 * lr + 1.0420 * lg` (increases G!).
        assert!(
            p3_px[1] >= u_px[1] && p3_px != u_px,
            "expected Display P3 shift: p3={p3_px:?} vs untagged={u_px:?}"
        );

        // 2. Neutral gray preserved under Display P3 -> sRGB
        let gray_untagged =
            build_single_heic(GRAY16_ANNEXB, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        let gray_p3 = build_single_heic(
            GRAY16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[(false, build_colr_nclx(12, 13, 2, false))],
        );
        let gu_path = dir.path().join("gray_u.heic");
        let gp_path = dir.path().join("gray_p3.heic");
        std::fs::write(&gu_path, &gray_untagged).unwrap();
        std::fs::write(&gp_path, &gray_p3).unwrap();
        let gu_px = decode(&gu_path).unwrap().to_rgb8().get_pixel(8, 8).0;
        let gp_px = decode(&gp_path).unwrap().to_rgb8().get_pixel(8, 8).0;
        assert!(
            gu_px.iter().zip(gp_px).all(|(&a, b)| a.abs_diff(b) <= 1),
            "neutral gray should be preserved: gu={gu_px:?} gp={gp_px:?}"
        );

        // 3. Display P3 ICC profile (`prof` with rXYZ/gXYZ/bXYZ and `mluc` desc)
        let icc_xyz = make_icc_profile(Some((0.5151, 0.2920, 0.1571)), Some("Display P3"), true);
        let p3_icc = build_single_heic(
            GREEN16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[(false, build_colr_prof(&icc_xyz))],
        );
        let p3_icc_path = dir.path().join("p3_icc.heic");
        std::fs::write(&p3_icc_path, &p3_icc).unwrap();
        assert_eq!(
            decode(&p3_icc_path).unwrap().to_rgb8().get_pixel(8, 8).0,
            p3_px
        );

        // Display P3 ICC via `mluc` desc fallback (without XYZ tags)
        let icc_mluc = make_icc_profile(None, Some("Display P3"), true);
        let p3_mluc = build_single_heic(
            GREEN16_ANNEXB,
            b"heic",
            &[b"mif1"],
            16,
            16,
            1,
            8,
            &[(false, build_colr_prof(&icc_mluc))],
        );
        let p3_mluc_path = dir.path().join("p3_mluc.heic");
        std::fs::write(&p3_mluc_path, &p3_mluc).unwrap();
        assert_eq!(
            decode(&p3_mluc_path).unwrap().to_rgb8().get_pixel(8, 8).0,
            p3_px
        );

        // 4. hvcC VUI fallback (no `colr` box, SPS VUI has primaries=12), both single item and grid tile
        let p3_vui = build_single_heic(RED16_P3VUI_ANNEXB, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        let p3_vui_path = dir.path().join("p3_vui.heic");
        std::fs::write(&p3_vui_path, &p3_vui).unwrap();
        assert!(should_convert_display_p3(&p3_vui, 1).unwrap());
        let _ = decode(&p3_vui_path).unwrap();

        let tile_ispe = build_ispe(16, 16);
        let (hvcc_vui, pay_vui) = build_hvcc(RED16_P3VUI_ANNEXB, 1, 8);
        let grid_vui = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &[
                ItemSpec {
                    id: 1,
                    kind: *b"grid",
                    payload: vec![0, 0, 0, 0, 0, 16, 0, 16],
                    props: vec![(false, &tile_ispe)],
                },
                ItemSpec {
                    id: 2,
                    kind: *b"hvc1",
                    payload: pay_vui,
                    props: vec![(false, &tile_ispe), (true, &hvcc_vui)],
                },
            ],
            &[build_iref_entry(b"dimg", 1, &[2])],
            &[],
            &[],
        );
        assert!(should_convert_display_p3(&grid_vui, 1).unwrap());

        // 5. 10-bit Display P3 (`Rgb16`) and 10-bit premultiplied RGBA (`Rgba16`)
        let p3_10 = build_single_heic(
            GREEN16_10_420_ANNEXB,
            b"heix",
            &[b"mif1"],
            16,
            16,
            1,
            10,
            &[(false, build_colr_nclx(12, 13, 2, false))],
        );
        let p3_10_path = dir.path().join("p3_10.heic");
        std::fs::write(&p3_10_path, &p3_10).unwrap();
        match decode(&p3_10_path).unwrap() {
            DynamicImage::ImageRgb16(buf) => {
                let px = buf.get_pixel(8, 8).0;
                assert!(px[1] > 40_000 && px[0] == 0, "10-bit P3->sRGB={px:?}");
            }
            other => panic!("expected Rgb16, got {:?}", other.color()),
        }

        let ispe16 = build_ispe(16, 16);
        let (hvcc_c10, pay_c10) = build_hvcc(GREEN16_10_420_ANNEXB, 1, 10);
        let (hvcc_a8, pay_a8) = build_hvcc(ALPHA16_400_ANNEXB, 0, 8);
        let aux_alpha = build_auxc(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
        let p3_colr = build_colr_nclx(12, 13, 2, false);
        let rgba16_prem = assemble_heic(
            b"heix",
            &[b"mif1"],
            1,
            &[
                ItemSpec {
                    id: 1,
                    kind: *b"hvc1",
                    payload: pay_c10,
                    props: vec![(false, &ispe16), (true, &hvcc_c10), (false, &p3_colr)],
                },
                ItemSpec {
                    id: 2,
                    kind: *b"hvc1",
                    payload: pay_a8,
                    props: vec![(false, &ispe16), (true, &hvcc_a8), (false, &aux_alpha)],
                },
            ],
            &[
                build_iref_entry(b"auxl", 2, &[1]),
                build_iref_entry(b"prem", 1, &[2]),
            ],
            &[],
            &[],
        );
        let rgba16_path = dir.path().join("rgba16_prem.heic");
        std::fs::write(&rgba16_path, &rgba16_prem).unwrap();
        match decode(&rgba16_path).unwrap() {
            DynamicImage::ImageRgba16(buf) => {
                let px = buf.get_pixel(8, 8).0;
                assert!(
                    px[1] > 50_000 && px[3] > 25_000 && px[3] < 40_000,
                    "Rgba16={px:?}"
                );
            }
            other => panic!("expected Rgba16, got {:?}", other.color()),
        }

        // 5. HDR transfer guard: transfer=16 (PQ) or 18 (HLG) must skip Display P3 SDR conversion
        for trc in [16u16, 18u16] {
            let hdr_bytes = build_single_heic(
                GREEN16_ANNEXB,
                b"heic",
                &[b"mif1"],
                16,
                16,
                1,
                8,
                &[
                    (false, build_colr_nclx(12, trc, 9, false)),
                    (false, build_colr_prof(&icc_xyz)),
                ],
            );
            assert!(
                !should_convert_display_p3(&hdr_bytes, 1).unwrap(),
                "HDR transfer {trc} must bypass SDR Display P3 matrix"
            );
        }
    }

    #[test]
    fn animated_sequences_are_rejected_with_validate_error() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        let handler = ImageConverterHandler;
        for brand in [b"msf1", b"hevc", b"hevx", b"hevm", b"hevs"] {
            let compat: &[&[u8; 4]] = if brand == b"msf1" {
                &[b"hevc", b"isom"]
            } else {
                &[b"isom"]
            };
            let mut bytes = ftyp(brand, compat);
            bytes.extend_from_slice(&be_box(b"moov", &[]));
            let path = dir
                .path()
                .join(format!("{}.heic", String::from_utf8_lossy(brand)));
            std::fs::write(&path, &bytes).unwrap();
            for err in [
                dimensions(&path).unwrap_err(),
                decode(&path).unwrap_err(),
                handler.validate(&request(&path, &out, "png")).unwrap_err(),
            ] {
                assert!(
                    matches!(&err, AppError::Validate(m) if m.contains("Animated HEIF")),
                    "brand {brand:?}: unexpected {err:?}"
                );
            }
        }
    }

    #[test]
    fn malformed_truncated_overclaim_and_bombs_are_rejected_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.png");
        let handler = ImageConverterHandler;

        // 1. Truncated container
        let trunc = dir.path().join("trunc.heic");
        std::fs::write(&trunc, &HEIC_FIXTURE[..32]).unwrap();
        assert!(dimensions(&trunc).is_err());
        assert!(decode(&trunc).is_err());

        // 2. `mdat` claiming 64 GiB inside a 76-byte file
        let mut mdat_bomb = ftyp(b"heic", &[b"mif1"]);
        mdat_bomb.extend_from_slice(&1u32.to_be_bytes());
        mdat_bomb.extend_from_slice(b"mdat");
        mdat_bomb.extend_from_slice(&(1u64 << 36).to_be_bytes());
        mdat_bomb.resize(76, 0);
        let mdat_path = dir.path().join("mdat_bomb.heic");
        std::fs::write(&mdat_path, &mdat_bomb).unwrap();
        assert!(matches!(
            dimensions(&mdat_path).unwrap_err(),
            AppError::Probe(m) if m.contains("`mdat` box claims")
        ));

        // 3. `meta` claiming > MAX_META_BYTES
        let mut meta_bomb = ftyp(b"heic", &[b"mif1"]);
        meta_bomb.extend_from_slice(&((isobmff::MAX_META_BYTES as u32) + 1024).to_be_bytes());
        meta_bomb.extend_from_slice(b"meta");
        meta_bomb.resize(64, 0);
        let meta_path = dir.path().join("meta_bomb.heic");
        std::fs::write(&meta_path, &meta_bomb).unwrap();
        assert!(matches!(
            dimensions(&meta_path).unwrap_err(),
            AppError::Probe(m) if m.contains("`meta` box claims")
        ));

        // 4. `iloc` box claiming more bytes than parent
        let mut iloc_bomb = HEIC_FIXTURE.to_vec();
        let at = iloc_bomb.windows(4).position(|w| w == b"iloc").unwrap() - 4;
        iloc_bomb[at..at + 4].copy_from_slice(&0x7FFF_FFF0u32.to_be_bytes());
        let iloc_path = dir.path().join("iloc_bomb.heic");
        std::fs::write(&iloc_path, &iloc_bomb).unwrap();
        assert!(matches!(
            dimensions(&iloc_path).unwrap_err(),
            AppError::Probe(m) if m.contains("`iloc` box claims")
        ));

        // 5. `iref` claiming overflowing reference_count
        let mut iref_body = Vec::new();
        iref_body.extend_from_slice(&1u16.to_be_bytes());
        iref_body.extend_from_slice(&50u16.to_be_bytes());
        iref_body.extend_from_slice(&2u16.to_be_bytes());
        let mut iref_bomb = ftyp(b"heic", &[b"mif1"]);
        let mut meta_kids = build_hdlr_pict();
        meta_kids.extend_from_slice(&build_pitm(1));
        meta_kids.extend_from_slice(&full_box(b"iref", 0, 0, &be_box(b"prem", &iref_body)));
        iref_bomb.extend_from_slice(&full_box(b"meta", 0, 0, &meta_kids));
        let iref_path = dir.path().join("iref_bomb.heic");
        std::fs::write(&iref_path, &iref_bomb).unwrap();
        assert!(matches!(
            dimensions(&iref_path).unwrap_err(),
            AppError::Probe(_)
        ));

        // 6. > 100 MP image rejected before decoding pixels
        let huge = build_single_heic(RED16_ANNEXB, b"heic", &[b"mif1"], 12_000, 10_000, 1, 8, &[]);
        let huge_path = dir.path().join("huge.heic");
        std::fs::write(&huge_path, &huge).unwrap();
        assert_eq!(dimensions(&huge_path).unwrap(), (12_000, 10_000));
        for err in [
            decode(&huge_path).unwrap_err(),
            handler
                .validate(&request(&huge_path, &out, "png"))
                .unwrap_err(),
        ] {
            assert!(
                matches!(&err, AppError::Validate(m) if m.contains("exceed safe limit") || m.contains("pixel limit")),
                "unexpected huge error: {err:?}"
            );
        }

        // 7. > 4096 grid tiles rejected cleanly
        let grid_bomb_payload = vec![0u8, 0, 63, 64, 0, 0, 0, 64, 0, 0, 0, 64]; // 64 * 65 = 4160 tiles
        let grid_ispe = build_ispe(64, 64);
        let grid_bomb = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &[ItemSpec {
                id: 1,
                kind: *b"grid",
                payload: grid_bomb_payload,
                props: vec![(false, &grid_ispe)],
            }],
            &[],
            &[],
            &[],
        );
        let grid_path = dir.path().join("grid_bomb.heic");
        std::fs::write(&grid_path, &grid_bomb).unwrap();
        assert!(matches!(
            dimensions(&grid_path).unwrap_err(),
            AppError::Validate(m) if m.contains("4096 tiles")
        ));
        assert!(matches!(
            decode(&grid_path).unwrap_err(),
            AppError::Validate(m) if m.contains("4096 tiles")
        ));
    }

    /// Writes bits most significant first, for hand-made parameter sets.
    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl BitWriter {
        fn put(&mut self, v: u32, n: u32) {
            for i in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= (((v >> i) & 1) as u8) << (7 - self.bits % 8);
                self.bits += 1;
            }
        }

        fn ue(&mut self, v: u32) {
            let code = v + 1;
            let len = 32 - code.leading_zeros();
            self.put(0, len - 1);
            self.put(code, len);
        }
    }

    /// An SPS NAL unit for an 8-bit 4:2:0 `width x height` picture, with an
    /// optional conformance window in chroma units (left, right, top, bottom).
    fn build_sps_nal(width: u32, height: u32, window: Option<[u32; 4]>) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(0, 4); // sps_video_parameter_set_id
        w.put(0, 3); // sps_max_sub_layers_minus1
        w.put(1, 1); // sps_temporal_id_nesting_flag
        w.put(0, 3); // general_profile_space, general_tier_flag
        w.put(3, 5); // general_profile_idc: Main Still Picture
        w.put(1 << 28, 32); // compatibility flag 3
        w.put(0b1101, 4);
        w.put(0, 22);
        w.put(0, 22); // reserved 43 bits and general_inbld_flag
        w.put(30, 8); // general_level_idc
        w.ue(0); // sps_seq_parameter_set_id
        w.ue(1); // chroma_format_idc: 4:2:0
        w.ue(width);
        w.ue(height);
        match window {
            Some(offsets) => {
                w.put(1, 1);
                for v in offsets {
                    w.ue(v);
                }
            }
            None => w.put(0, 1),
        }
        for v in [0, 0, 4] {
            w.ue(v); // bit depths, log2_max_pic_order_cnt_lsb_minus4
        }
        w.put(1, 1); // sps_sub_layer_ordering_info_present_flag
        for v in [0, 0, 0, 0, 3, 0, 3, 0, 0] {
            w.ue(v); // ordering info, block and transform sizes
        }
        w.put(0, 4); // scaling list, AMP, SAO, PCM
        w.ue(0); // num_short_term_ref_pic_sets
        w.put(0, 5); // long-term refs, TMVP, smoothing, VUI, extensions
        w.put(1, 1); // rbsp_stop_one_bit
        let mut nal = vec![33 << 1, 1];
        let mut zeros = 0;
        for b in w.bytes {
            if zeros >= 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            nal.push(b);
        }
        nal
    }

    /// `QUAD16_ANNEXB` with its SPS replaced by `sps`.
    fn annexb_with_sps(sps: &[u8]) -> Vec<u8> {
        let (vps, _, pps, vcl) = split_annexb_nals(QUAD16_ANNEXB);
        let mut out = Vec::new();
        for nal in vps.into_iter().chain([sps]).chain(pps).chain(vcl) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }

    /// A 16x16 one-image HEIC with `mdat` ahead of `meta`, so `meta` can be
    /// any size. `iloc` gets the payload's file offset and length; `ipma`
    /// gets `ipma_junk` extra empty entries for items that do not exist.
    fn heic_mdat_first(iloc: impl FnOnce(u32, u32) -> Vec<u8>, ipma_junk: u32) -> Vec<u8> {
        let (hvcc, payload) = build_hvcc(QUAD16_ANNEXB, 1, 8);
        let mut out = ftyp(b"heic", &[b"mif1"]);
        let offset = u32::try_from(out.len() + 8).unwrap();
        out.extend(be_box(b"mdat", &payload));

        let mut ipco = build_ispe(16, 16);
        ipco.extend(&hvcc);
        let mut ipma = (1 + ipma_junk).to_be_bytes().to_vec();
        ipma.extend([0, 0, 0, 1, 2, 0x01, 0x82]);
        for id in 0..ipma_junk {
            ipma.extend((1000 + id).to_be_bytes());
            ipma.push(0);
        }
        let mut iprp = be_box(b"ipco", &ipco);
        iprp.extend(full_box(b"ipma", 1, 0, &ipma));

        let mut meta = build_hdlr_pict();
        meta.extend(build_pitm(1));
        let mut iinf = 1u16.to_be_bytes().to_vec();
        iinf.extend(build_infe(1, b"hvc1"));
        meta.extend(full_box(b"iinf", 0, 0, &iinf));
        meta.extend(iloc(offset, u32::try_from(payload.len()).unwrap()));
        meta.extend(be_box(b"iprp", &iprp));
        out.extend(full_box(b"meta", 0, 0, &meta));
        out
    }

    fn write_temp(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn coded_picture_larger_than_declared_is_refused_before_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let huge = annexb_with_sps(&build_sps_nal(65_528, 16_384, None));

        // A 16x16 `ispe` in front of a stream coding 65528x16384 (about 3 GB
        // of planes in the decoder).
        let lie = build_single_heic(&huge, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        let err = decode(&write_temp(dir.path(), "lie.heic", &lie)).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("codes a 65528x16384 picture where the file declares 16x16")),
            "unexpected error: {err:?}"
        );

        // The same picture cropped down to 16x16 by its conformance window.
        let cropped = annexb_with_sps(&build_sps_nal(
            65_528,
            16_384,
            Some([0, (65_528 - 16) / 2, 0, (16_384 - 16) / 2]),
        ));
        let lie = build_single_heic(&cropped, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        let err = decode(&write_temp(dir.path(), "crop.heic", &lie)).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("codes a 65528x16384 picture")),
            "unexpected error: {err:?}"
        );

        // A normal rounding crop (24 coded, 16 shown) passes the check.
        let rounded = annexb_with_sps(&build_sps_nal(24, 16, Some([0, 4, 0, 0])));
        let ok = build_single_heic(&rounded, b"heic", &[b"mif1"], 16, 16, 1, 8, &[]);
        check_coded_sizes(&ok, 1).unwrap();
        check_coded_sizes(HEIC_FIXTURE, 1).unwrap();

        // An alpha plane hiding the huge picture behind a 16x16 `ispe`.
        let ispe = build_ispe(16, 16);
        let (hvcc_c, pay_c) = build_hvcc(RED16_ANNEXB, 1, 8);
        let (hvcc_a, pay_a) = build_hvcc(&huge, 1, 8);
        let aux_alpha = build_auxc(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
        let items = [
            ItemSpec {
                id: 1,
                kind: *b"hvc1",
                payload: pay_c,
                props: vec![(false, &ispe), (true, &hvcc_c)],
            },
            ItemSpec {
                id: 2,
                kind: *b"hvc1",
                payload: pay_a,
                props: vec![(false, &ispe), (true, &hvcc_a), (false, &aux_alpha)],
            },
        ];
        let alpha = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &items,
            &[build_iref_entry(b"auxl", 2, &[1])],
            &[],
            &[],
        );
        let err = decode(&write_temp(dir.path(), "alpha.heic", &alpha)).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("codes a 65528x16384 picture")),
            "unexpected error: {err:?}"
        );

        // A 64x64 grid whose four tiles honestly declare 8192x8192 each.
        let big = annexb_with_sps(&build_sps_nal(8192, 8192, None));
        let (hvcc_t, pay_t) = build_hvcc(&big, 1, 8);
        let tile_ispe = build_ispe(8192, 8192);
        let grid_ispe = build_ispe(64, 64);
        let mut items = vec![ItemSpec {
            id: 1,
            kind: *b"grid",
            payload: vec![0, 0, 1, 1, 0, 64, 0, 64],
            props: vec![(false, &grid_ispe)],
        }];
        for id in 2..=5 {
            items.push(ItemSpec {
                id,
                kind: *b"hvc1",
                payload: pay_t.clone(),
                props: vec![(false, &tile_ispe), (true, &hvcc_t)],
            });
        }
        let grid = assemble_heic(
            b"heic",
            &[b"mif1"],
            1,
            &items,
            &[build_iref_entry(b"dimg", 1, &[2, 3, 4, 5])],
            &[],
            &[],
        );
        let err = decode(&write_temp(dir.path(), "grid.heic", &grid)).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("grid of 8192x8192 tiles does not match its 64x64 size")),
            "unexpected error: {err:?}"
        );

        assert!(grid_axis_fits(2, 16, 28));
        assert!(grid_axis_fits(1, 512, 100));
        assert!(!grid_axis_fits(2, 16, 33));
        assert!(!grid_axis_fits(2, 16, 16));
        assert!(!grid_axis_fits(1, 4096, 64));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn items_built_from_other_items_are_refused_without_hanging() {
        // Items 1..=8 each made of 16 one-byte pieces of the next, item 9 in
        // `mdat`: a decoder reassembling the chain does 16^8 copies.
        let chained = heic_mdat_first(
            |offset, len| {
                let mut body = vec![0x44, 0x04]; // offset/length 4 bytes, index 4 bytes
                body.extend(9u16.to_be_bytes());
                for item in 1u16..=8 {
                    body.extend(item.to_be_bytes());
                    body.extend(2u16.to_be_bytes()); // construction method 2
                    body.extend(0u16.to_be_bytes());
                    body.extend(16u16.to_be_bytes());
                    for _ in 0..16 {
                        body.extend(u32::from(item + 1).to_be_bytes());
                        body.extend(0u32.to_be_bytes());
                        body.extend(1u32.to_be_bytes());
                    }
                }
                body.extend(9u16.to_be_bytes());
                body.extend([0, 0, 0, 0, 0, 1, 0, 0, 0, 0]); // method 0, one extent
                body.extend(offset.to_be_bytes());
                body.extend(len.to_be_bytes());
                full_box(b"iloc", 1, 0, &body)
            },
            0,
        );
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp(dir.path(), "chain.heic", &chained);
        let started = std::time::Instant::now();
        for err in [dimensions(&path).unwrap_err(), decode(&path).unwrap_err()] {
            assert!(
                matches!(&err, AppError::Probe(m) if m.contains("construction method 2")),
                "unexpected error: {err:?}"
            );
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        // The builder itself makes a file that decodes.
        let plain = heic_mdat_first(
            |offset, len| {
                let mut body = vec![0x44, 0x00, 0, 1, 0, 1, 0, 0, 0, 1];
                body.extend(offset.to_be_bytes());
                body.extend(len.to_be_bytes());
                full_box(b"iloc", 0, 0, &body)
            },
            0,
        );
        let path = write_temp(dir.path(), "plain.heic", &plain);
        let img = decode(&path).unwrap();
        assert_eq!((img.width(), img.height()), (16, 16));
    }

    #[test]
    fn huge_property_association_lists_are_refused_quickly() {
        let iloc = |offset: u32, len: u32| {
            let mut body = vec![0x44, 0x00, 0, 1, 0, 1, 0, 0, 0, 1];
            body.extend(offset.to_be_bytes());
            body.extend(len.to_be_bytes());
            full_box(b"iloc", 0, 0, &body)
        };
        // About 1 MB of entries for 200,000 distinct items.
        let junk = heic_mdat_first(iloc, 200_000);
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp(dir.path(), "ipma.heic", &junk);
        let started = std::time::Instant::now();
        for err in [dimensions(&path).unwrap_err(), decode(&path).unwrap_err()] {
            assert!(
                matches!(&err, AppError::Probe(m) if m.contains("property associations")),
                "unexpected error: {err:?}"
            );
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        // Up to the cap is still read.
        let many = heic_mdat_first(iloc, isobmff::MAX_ITEMS as u32 - 1);
        let path = write_temp(dir.path(), "many.heic", &many);
        assert_eq!(dimensions(&path).unwrap(), (16, 16));
    }
}
