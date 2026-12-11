// Bounded ISOBMFF container inspection & brand sniffing shared by AVIF and HEIC.
//
// External ISOBMFF parsers can trust declared box or item counts for memory
// allocations (e.g. a 76-byte file whose `mdat` box claims 64 GiB). Walking
// top-level boxes and `meta` child boxes up front ensures every box and item
// table fits inside the file before passing bytes to a codec.
use crate::app_error::AppError;
use image::DynamicImage;
use std::io::{Read, Seek, SeekFrom};

/// Largest `meta` box read into memory. Real files carry a few kilobytes of
/// item metadata; the cap only stops a crafted file from forcing a big read.
pub const MAX_META_BYTES: u64 = 16 * 1024 * 1024;

/// Smallest possible `infe` box: a full box header and nothing else.
pub const MIN_INFE_BYTES: u64 = 12;

/// Maximum number of tiles allowed in a single HEIC `grid` image.
pub const MAX_GRID_TILES: u64 = 4096;

/// Most items (`iinf`, `iloc`), item references (`iref`) and property
/// associations (`ipma`) one file may list. A camera file lists a few dozen,
/// a 4096-tile grid a few thousand; decoders look these lists up item by
/// item, so a crafted file listing hundreds of thousands costs minutes.
pub const MAX_ITEMS: u64 = 16_384;

/// Maximum size accepted for a top-level `ftyp` box when inspecting brands.
const MAX_FTYP_BYTES: u64 = 64 * 1024;

/// AVIF properties the decoder honours, or that change nothing about the pixels
/// it produces. Any other property an `ipma` entry marks essential is refused.
const UNDERSTOOD_AVIF: &[&[u8; 4]] = &[
    b"av1C", b"ispe", b"pixi", b"colr", b"auxC", b"clap", b"irot", b"imir",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsobmffKind {
    Avif,
    Heic,
    GenericHeif,
    M4a,
    Mov,
    Mp4,
}

fn is_avif_brand(brand: &[u8]) -> bool {
    // `MA1B` / `MA1A`: the AVIF Baseline and Advanced profile brands.
    matches!(brand, b"avif" | b"avis" | b"MA1B" | b"MA1A")
}

fn is_heic_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs"
    )
}

fn is_heif_meta_brand(brand: &[u8]) -> bool {
    matches!(brand, b"mif1" | b"msf1")
}

fn is_sequence_brand(brand: &[u8]) -> bool {
    matches!(brand, b"msf1" | b"hevc" | b"hevx" | b"hevm" | b"hevs")
}

/// Identifies the container family from an ISOBMFF `ftyp` header prefix.
pub fn sniff_ftyp_kind(header: &[u8]) -> Option<IsobmffKind> {
    if header.len() < 12 || &header[4..8] != b"ftyp" {
        return None;
    }
    let ftyp_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if ftyp_size != 0 && ftyp_size < 12 {
        return None;
    }
    let end = if ftyp_size == 0 {
        header.len()
    } else {
        ftyp_size.min(header.len())
    };
    let major = &header[8..12];
    let compat = if end >= 16 { &header[16..end] } else { &[] };

    if is_avif_brand(major)
        || (is_heif_meta_brand(major) && compat.chunks_exact(4).any(is_avif_brand))
    {
        return Some(IsobmffKind::Avif);
    }
    if is_heic_brand(major)
        || (is_heif_meta_brand(major) && compat.chunks_exact(4).any(is_heic_brand))
    {
        return Some(IsobmffKind::Heic);
    }
    if is_heif_meta_brand(major) {
        return Some(IsobmffKind::GenericHeif);
    }
    if matches!(major, b"M4A " | b"M4B ") {
        return Some(IsobmffKind::M4a);
    }
    if major == b"qt  " {
        return Some(IsobmffKind::Mov);
    }
    Some(IsobmffKind::Mp4)
}

pub fn is_avif(header: &[u8]) -> bool {
    sniff_ftyp_kind(header) == Some(IsobmffKind::Avif)
}

pub fn is_heic(header: &[u8]) -> bool {
    sniff_ftyp_kind(header) == Some(IsobmffKind::Heic)
}

/// Item type of the picture a HEIF file shows (`hvc1`, `av01`, `jpeg`...),
/// read from as many leading bytes of the file as are given. For a `grid` or
/// `iden` derivation it is the type of the first input image. `None` when the
/// bytes stop before the answer or do not parse; never panics.
pub fn heif_primary_codec(file: &[u8]) -> Option<[u8; 4]> {
    let meta = lenient_children(file)
        .into_iter()
        .find(|c| &c.kind == b"meta")?
        .body;
    let label = "HEIF";
    let mut primary = None;
    let mut types: Vec<(u32, [u8; 4])> = Vec::new();
    let mut derived_from: Vec<(u32, u32)> = Vec::new();
    for child in lenient_children(meta.get(4..)?) {
        match &child.kind {
            b"pitm" => primary = read_pitm(child.body, label).ok(),
            b"iinf" => check_iinf_with_types(child.body, label, &mut types).ok()?,
            b"iref" => {
                let mut r = Bytes(child.body, label);
                let (version, _) = r.full_box().ok()?;
                for reference in lenient_children(r.0) {
                    if &reference.kind != b"dimg" {
                        continue;
                    }
                    let mut rr = Bytes(reference.body, label);
                    let id = |rr: &mut Bytes<'_, '_>| match version {
                        0 => rr.u16().map(u32::from),
                        _ => rr.u32(),
                    };
                    let (Ok(from), Ok(count)) = (id(&mut rr), rr.u16()) else {
                        continue;
                    };
                    if let (true, Ok(first)) = (count > 0, id(&mut rr)) {
                        derived_from.push((from, first));
                    }
                }
            }
            _ => {}
        }
    }
    let type_of = |id: u32| types.iter().find(|(i, _)| *i == id).map(|(_, t)| *t);
    let primary = primary?;
    let kind = type_of(primary)?;
    if matches!(&kind, b"grid" | b"iden") {
        let (_, first) = derived_from.iter().find(|(from, _)| *from == primary)?;
        return type_of(*first);
    }
    Some(kind)
}

/// Child boxes of `data` up to the first one that does not fit. The last
/// box may run past the end of a short head; it gets what is there.
fn lenient_children(data: &[u8]) -> Vec<Child<'_>> {
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 8 {
        let mut r = Bytes(rest, "HEIF");
        let (Ok(size32), Ok(kind)) = (r.u32(), r.kind()) else {
            break;
        };
        let (size, header_len) = match size32 {
            0 => (rest.len() as u64, 8),
            1 => match r.u64() {
                Ok(n) => (n, 16),
                Err(_) => break,
            },
            n => (u64::from(n), 8),
        };
        if size < header_len {
            break;
        }
        let end = usize::try_from(size).map_or(rest.len(), |s| s.min(rest.len()));
        let Some(body) = rest.get(header_len as usize..end) else {
            break;
        };
        out.push(Child { kind, body });
        if (end as u64) < size {
            break;
        }
        rest = &rest[end..];
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror {
    /// `imir` axis 1: left and right swap (Exif orientation 2).
    LeftRight,
    /// `imir` axis 0: top and bottom swap (Exif orientation 4).
    TopBottom,
}

/// `clap`: a clean-aperture size and centre offset, as fractions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanAperture {
    width: (u32, u32),
    height: (u32, u32),
    horiz_off: (i32, u32),
    vert_off: (i32, u32),
}

/// A crop rectangle in whole pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn unsupported_crop(label: &str) -> AppError {
    AppError::Probe(format!(
        "Unsupported {label}: its clean-aperture crop is not a whole-pixel rectangle inside the image."
    ))
}

impl CleanAperture {
    fn parse(body: &[u8], label: &str) -> Result<Self, AppError> {
        let mut r = Bytes(body, label);
        let mut v = [0u32; 8];
        for slot in &mut v {
            *slot = r.u32()?;
        }
        // The offsets' numerators are signed, as libavif reads them.
        Ok(Self {
            width: (v[0], v[1]),
            height: (v[2], v[3]),
            horiz_off: (v[4] as i32, v[5]),
            vert_off: (v[6] as i32, v[7]),
        })
    }

    /// The crop inside a `width x height` image (ISO/IEC 14496-12 12.1.4: the
    /// aperture is centred at `(size - 1) / 2 + offset`).
    pub fn rect(&self, width: u32, height: u32) -> Result<Rect, AppError> {
        let (x, w) = Self::axis(self.width, self.horiz_off, width)?;
        let (y, h) = Self::axis(self.height, self.vert_off, height)?;
        Ok(Rect {
            x,
            y,
            width: w,
            height: h,
        })
    }

    /// Start and length of the crop along one axis of `full` pixels.
    fn axis(size: (u32, u32), off: (i32, u32), full: u32) -> Result<(u32, u32), AppError> {
        let (size_n, size_d) = (i128::from(size.0), i128::from(size.1));
        let (off_n, off_d) = (i128::from(off.0), i128::from(off.1));
        if size_d == 0 || off_d == 0 || size_n % size_d != 0 {
            return Err(unsupported_crop("AVIF"));
        }
        let len = size_n / size_d;
        let full = i128::from(full);
        if len <= 0 || len > full {
            return Err(unsupported_crop("AVIF"));
        }
        // start = (full - 1)/2 + off - (len - 1)/2 = off + (full - len)/2
        let num = 2 * off_n + (full - len) * off_d;
        let den = 2 * off_d;
        if num % den != 0 {
            return Err(unsupported_crop("AVIF"));
        }
        let start = num / den;
        if start < 0 || start + len > full {
            return Err(unsupported_crop("AVIF"));
        }
        // Both lie in 0..=full, which came from a u32.
        Ok((start as u32, len as u32))
    }
}

/// What the primary item asks to be done to the decoded picture, applied in
/// the MIAF order: crop, then rotate, then mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Transforms {
    pub crop: Option<CleanAperture>,
    /// `irot`: quarter turns anti-clockwise, 0 to 3.
    pub quarter_turns: u8,
    pub mirror: Option<Mirror>,
}

impl Transforms {
    /// Size of the image shown for a coded `width x height` picture.
    pub fn output_size(&self, width: u32, height: u32) -> Result<(u32, u32), AppError> {
        let (w, h) = match self.crop {
            Some(clap) => {
                let r = clap.rect(width, height)?;
                (r.width, r.height)
            }
            None => (width, height),
        };
        Ok(if self.quarter_turns % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        })
    }

    pub fn apply(&self, mut img: DynamicImage) -> Result<DynamicImage, AppError> {
        if let Some(clap) = self.crop {
            let r = clap.rect(img.width(), img.height())?;
            if (r.width, r.height) != (img.width(), img.height()) {
                img = img.crop_imm(r.x, r.y, r.width, r.height);
            }
        }
        // `image` rotates clockwise; `irot` counts anti-clockwise.
        img = match self.quarter_turns {
            1 => img.rotate270(),
            2 => img.rotate180(),
            3 => img.rotate90(),
            _ => img,
        };
        Ok(match self.mirror {
            Some(Mirror::LeftRight) => img.fliph(),
            Some(Mirror::TopBottom) => img.flipv(),
            None => img,
        })
    }
}

/// Metadata summary produced by `inspect_heic`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeicContainerInfo {
    pub has_meta: bool,
    pub meta_handler: Option<[u8; 4]>,
    pub has_pitm: bool,
    pub has_moov: bool,
    pub has_sequence_brand: bool,
    pub premultiplied_alpha: bool,
    pub grid_tiles: Option<u64>,
}

fn malformed(label: &str, detail: impl std::fmt::Display) -> AppError {
    AppError::Probe(format!(
        "Malformed {label}: {detail}. The file is damaged or was not written correctly."
    ))
}

fn too_many(label: &str, what: &str, count: u64) -> AppError {
    AppError::Probe(format!(
        "Unsupported {label}: it lists {count} {what}, more than the {MAX_ITEMS} ZeroConverter reads."
    ))
}

fn io_error(label: &str, e: std::io::Error) -> AppError {
    AppError::Probe(format!("Failed to read {label}: {e}"))
}

fn box_name(kind: [u8; 4]) -> String {
    kind.iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// Checks a declared box size against the bytes that are really available.
fn check_size(
    label: &str,
    kind: [u8; 4],
    size: u64,
    header_len: u64,
    available: u64,
) -> Result<(), AppError> {
    if size < header_len {
        return Err(malformed(
            label,
            format_args!(
                "the `{}` box has an invalid size ({size} bytes)",
                box_name(kind)
            ),
        ));
    }
    if size > available {
        return Err(malformed(
            label,
            format_args!(
                "the `{}` box claims {size} bytes but only {available} are left",
                box_name(kind)
            ),
        ));
    }
    Ok(())
}

/// Big-endian reads over a byte slice that fail instead of panicking.
struct Bytes<'a, 'b>(&'a [u8], &'b str);

impl<'a, 'b> Bytes<'a, 'b> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AppError> {
        if self.0.len() < n {
            return Err(malformed(self.1, "a box ends in the middle of a field"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, AppError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, AppError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, AppError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, AppError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }

    fn kind(&mut self) -> Result<[u8; 4], AppError> {
        let b = self.take(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }

    /// Version and flags of a full box.
    fn full_box(&mut self) -> Result<(u8, u32), AppError> {
        let word = self.u32()?;
        Ok(((word >> 24) as u8, word & 0x00FF_FFFF))
    }

    fn remaining(&self) -> u64 {
        self.0.len() as u64
    }
}

struct Child<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// Splits `data` into child boxes, each checked to fit inside `data`.
fn children<'a>(data: &'a [u8], label: &str) -> Result<Vec<Child<'a>>, AppError> {
    let mut out = Vec::new();
    let mut rest = Bytes(data, label);
    while rest.remaining() > 0 {
        let available = rest.remaining();
        let start = rest.0;
        let size32 = rest.u32()?;
        let kind = rest.kind()?;
        let (size, header_len) = match size32 {
            0 => {
                return Err(malformed(
                    label,
                    format_args!("the `{}` box has no size", box_name(kind)),
                ))
            }
            1 => (rest.u64()?, 16),
            n => (u64::from(n), 8),
        };
        check_size(label, kind, size, header_len, available)?;
        // Both fit in `data`, which is a slice: the casts cannot truncate.
        let body = &start[header_len as usize..size as usize];
        out.push(Child { kind, body });
        rest = Bytes(&start[size as usize..], label);
    }
    Ok(out)
}

/// Reads the next top-level box header at `pos`, validating its size against `available`.
fn read_top_box_header<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    available: u64,
    label: &str,
) -> Result<([u8; 4], u64, u64), AppError> {
    reader
        .seek(SeekFrom::Start(pos))
        .map_err(|e| io_error(label, e))?;
    let mut head = [0u8; 8];
    reader
        .read_exact(&mut head)
        .map_err(|e| io_error(label, e))?;
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let kind = [head[4], head[5], head[6], head[7]];
    let (size, header_len) = match size32 {
        // Size 0: the box runs to the end of the file.
        0 => (available, 8),
        1 => {
            if available < 16 {
                return Err(malformed(
                    label,
                    format_args!("the `{}` box header is cut short", box_name(kind)),
                ));
            }
            let mut large = [0u8; 8];
            reader.read_exact(&mut large).map_err(|_| {
                malformed(
                    label,
                    format_args!("the `{}` box header is cut short", box_name(kind)),
                )
            })?;
            (u64::from_be_bytes(large), 16)
        }
        n => (u64::from(n), 8),
    };
    check_size(label, kind, size, header_len, available)?;
    Ok((kind, size, header_len))
}

/// Walks the file's top-level boxes and the item boxes in `meta`, and returns
/// the primary item's transforms. Leaves the reader at the start of the file.
pub fn inspect<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<Transforms, AppError> {
    inspect_with_label(reader, file_len, "AVIF")
}

/// Same as `inspect`, parameterizing the format label used in error messages.
pub fn inspect_with_label<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    label: &str,
) -> Result<Transforms, AppError> {
    let mut pos = 0u64;
    let mut meta: Option<Vec<u8>> = None;
    // Fewer than 8 trailing bytes cannot hold a box header; avif-parse stops
    // there too.
    while file_len - pos >= 8 {
        let available = file_len - pos;
        let (kind, size, header_len) = read_top_box_header(reader, pos, available, label)?;
        if &kind == b"meta" && meta.is_none() {
            let len = size - header_len;
            if len > MAX_META_BYTES {
                return Err(malformed(
                    label,
                    format_args!(
                        "its metadata box is {len} bytes, more than the {MAX_META_BYTES} allowed"
                    ),
                ));
            }
            // `len` was checked against the file and the cap above.
            let mut body = vec![0u8; len as usize];
            reader
                .read_exact(&mut body)
                .map_err(|e| io_error(label, e))?;
            meta = Some(body);
        }
        pos += size;
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| io_error(label, e))?;
    // A missing or second `meta` box is reported by avif-parse.
    match meta {
        Some(body) => inspect_meta(&body, label),
        None => Ok(Transforms::default()),
    }
}

fn inspect_meta(meta: &[u8], label: &str) -> Result<Transforms, AppError> {
    let mut r = Bytes(meta, label);
    let (version, _) = r.full_box()?;
    if version != 0 {
        // avif-parse refuses other versions with its own message.
        return Ok(Transforms::default());
    }
    let mut primary = None;
    let mut properties: Vec<Child<'_>> = Vec::new();
    let mut associations: Vec<&[u8]> = Vec::new();
    for child in children(r.0, label)? {
        match &child.kind {
            b"pitm" => primary = Some(read_pitm(child.body, label)?),
            b"iinf" => check_iinf(child.body, label)?,
            b"iloc" => check_iloc(child.body, label)?,
            b"iref" => {
                let mut r = Bytes(child.body, label);
                r.full_box()?;
                children(r.0, label)?;
            }
            b"iprp" => {
                for prop_box in children(child.body, label)? {
                    match &prop_box.kind {
                        // A later `ipco` replaces an earlier one, as in avif-parse.
                        b"ipco" => properties = children(prop_box.body, label)?,
                        b"ipma" => associations.push(prop_box.body),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // A missing `pitm` is reported by avif-parse.
    let Some(primary) = primary else {
        return Ok(Transforms::default());
    };
    let mut transforms = Transforms::default();
    for ipma in associations {
        for (essential, index) in primary_associations(ipma, primary, label)? {
            // Index 0 means "no property".
            if index == 0 {
                continue;
            }
            let prop = properties.get(usize::from(index) - 1).ok_or_else(|| {
                malformed(
                    label,
                    format_args!(
                        "an item refers to property {index}, but there are only {}",
                        properties.len()
                    ),
                )
            })?;
            match &prop.kind {
                b"clap" => transforms.crop = Some(CleanAperture::parse(prop.body, label)?),
                b"irot" => transforms.quarter_turns = Bytes(prop.body, label).u8()? & 0b11,
                b"imir" => {
                    // ISO/IEC 23008-12:2022 6.5.12: axis 0 exchanges top and
                    // bottom, axis 1 left and right (as libavif and libheif).
                    transforms.mirror = Some(if Bytes(prop.body, label).u8()? & 1 == 0 {
                        Mirror::TopBottom
                    } else {
                        Mirror::LeftRight
                    })
                }
                kind if essential && !UNDERSTOOD_AVIF.contains(&kind) => {
                    return Err(AppError::Probe(format!(
                        "Unsupported {label}: the image needs its `{}` property, which ZeroConverter cannot apply.",
                        box_name(*kind)
                    )));
                }
                _ => {}
            }
        }
    }
    Ok(transforms)
}

/// Bounded pre-pass for HEIC/HEIF files. Verifies top-level and `meta` box
/// bounds, detects animated sequence brands and `moov` tracks, parses `iref`
/// `prem` associations, and computes `grid_tiles` when the primary item is a
/// `grid`. Leaves the reader at the start of the file.
pub fn inspect_heic<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Result<HeicContainerInfo, AppError> {
    let label = "HEIC";
    let mut info = HeicContainerInfo::default();
    let mut pos = 0u64;
    let mut meta: Option<Vec<u8>> = None;
    let mut checked_ftyp = false;

    while file_len - pos >= 8 {
        let available = file_len - pos;
        let (kind, size, header_len) = read_top_box_header(reader, pos, available, label)?;
        match &kind {
            b"ftyp" if !checked_ftyp => {
                checked_ftyp = true;
                let len = size - header_len;
                if len > MAX_FTYP_BYTES {
                    return Err(malformed(
                        label,
                        format_args!("its `ftyp` box is {len} bytes, larger than allowed"),
                    ));
                }
                let mut body = vec![0u8; len as usize];
                reader
                    .read_exact(&mut body)
                    .map_err(|e| io_error(label, e))?;
                if body.len() >= 4 && is_sequence_brand(&body[0..4]) {
                    info.has_sequence_brand = true;
                }
                if body.len() >= 8 && body[8..].chunks_exact(4).any(is_sequence_brand) {
                    info.has_sequence_brand = true;
                }
            }
            b"moov" => {
                info.has_moov = true;
            }
            b"meta" if meta.is_none() => {
                let len = size - header_len;
                if len > MAX_META_BYTES {
                    return Err(malformed(
                        label,
                        format_args!(
                            "its metadata box is {len} bytes, more than the {MAX_META_BYTES} allowed"
                        ),
                    ));
                }
                let mut body = vec![0u8; len as usize];
                reader
                    .read_exact(&mut body)
                    .map_err(|e| io_error(label, e))?;
                meta = Some(body);
            }
            _ => {}
        }
        pos += size;
    }

    if let Some(meta_body) = meta {
        info.has_meta = true;
        let mut r = Bytes(&meta_body, label);
        let (version, _) = r.full_box()?;
        if version == 0 {
            let mut primary_id: Option<u32> = None;
            let mut item_types: Vec<(u32, [u8; 4])> = Vec::new();
            let mut prem_from_ids: Vec<u32> = Vec::new();
            let mut iloc_body: Option<&[u8]> = None;
            let mut idat_body: Option<&[u8]> = None;
            let mut references = 0u64;
            let mut associations = 0u64;

            for child in children(r.0, label)? {
                match &child.kind {
                    b"hdlr" => {
                        let mut hr = Bytes(child.body, label);
                        let _ = hr.full_box()?;
                        let _pre_defined = hr.u32()?;
                        let handler = hr.kind()?;
                        if info.meta_handler.is_none() {
                            info.meta_handler = Some(handler);
                        }
                    }
                    b"pitm" => {
                        primary_id = Some(read_pitm(child.body, label)?);
                        info.has_pitm = true;
                    }
                    b"iinf" => {
                        check_iinf_with_types(child.body, label, &mut item_types)?;
                    }
                    b"iloc" => {
                        check_iloc(child.body, label)?;
                        iloc_body = Some(child.body);
                    }
                    b"idat" => {
                        idat_body = Some(child.body);
                    }
                    b"iref" => {
                        let mut ir = Bytes(child.body, label);
                        let (iref_ver, _) = ir.full_box()?;
                        if iref_ver > 1 {
                            return Err(malformed(
                                label,
                                format_args!("unsupported `iref` box version {iref_ver}"),
                            ));
                        }
                        let id_len: usize = if iref_ver == 0 { 2 } else { 4 };
                        let ref_boxes = children(ir.0, label)?;
                        references += ref_boxes.len() as u64;
                        if references > MAX_ITEMS {
                            return Err(too_many(label, "item references", references));
                        }
                        for ref_box in ref_boxes {
                            let mut rr = Bytes(ref_box.body, label);
                            let from_id = if iref_ver == 0 {
                                u32::from(rr.u16()?)
                            } else {
                                rr.u32()?
                            };
                            let ref_count = rr.u16()?;
                            let needed = usize::from(ref_count).checked_mul(id_len);
                            if needed.is_none_or(|n| (n as u64) > rr.remaining()) {
                                return Err(malformed(
                                    label,
                                    format_args!(
                                        "the `{}` item reference claims {ref_count} targets but has room for fewer",
                                        box_name(ref_box.kind)
                                    ),
                                ));
                            }
                            if &ref_box.kind == b"prem" {
                                prem_from_ids.push(from_id);
                            }
                        }
                    }
                    b"iprp" => {
                        for prop_box in children(child.body, label)? {
                            match &prop_box.kind {
                                b"ipco" => {
                                    children(prop_box.body, label)?;
                                }
                                b"ipma" => {
                                    associations += check_ipma(prop_box.body, label)?;
                                    if associations > MAX_ITEMS {
                                        return Err(too_many(
                                            label,
                                            "property associations",
                                            associations,
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }

            if let Some(pid) = primary_id {
                info.premultiplied_alpha = prem_from_ids.contains(&pid);
                if item_types
                    .iter()
                    .any(|(id, ty)| *id == pid && ty == b"grid")
                {
                    if let Some(iloc) = iloc_body {
                        info.grid_tiles = read_grid_tiles(iloc, pid, idat_body, reader, file_len)?;
                    }
                }
            }
        }
    }

    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| io_error(label, e))?;
    Ok(info)
}

fn read_pitm(body: &[u8], label: &str) -> Result<u32, AppError> {
    let mut r = Bytes(body, label);
    let (version, _) = r.full_box()?;
    if version == 0 {
        Ok(u32::from(r.u16()?))
    } else {
        r.u32()
    }
}

/// The `(essential, property index)` pairs an `ipma` box gives `item`.
fn primary_associations(body: &[u8], item: u32, label: &str) -> Result<Vec<(bool, u16)>, AppError> {
    let mut r = Bytes(body, label);
    let (version, flags) = r.full_box()?;
    let entries = r.u32()?;
    let mut out = Vec::new();
    // Every entry reads at least three bytes, so a false count runs out of
    // data and fails instead of looping on.
    for _ in 0..entries {
        let id = if version < 1 {
            u32::from(r.u16()?)
        } else {
            r.u32()?
        };
        let count = r.u8()?;
        for _ in 0..count {
            let (essential, index) = if flags & 1 == 1 {
                let v = r.u16()?;
                (v & 0x8000 != 0, v & 0x7FFF)
            } else {
                let v = r.u8()?;
                (v & 0x80 != 0, u16::from(v & 0x7F))
            };
            if id == item {
                out.push((essential, index));
            }
        }
    }
    Ok(out)
}

/// Checks an `ipma` box fits, and returns how many entries it lists.
fn check_ipma(body: &[u8], label: &str) -> Result<u64, AppError> {
    let mut r = Bytes(body, label);
    let (version, flags) = r.full_box()?;
    let entries = r.u32()?;
    if u64::from(entries) > MAX_ITEMS {
        return Err(too_many(label, "property associations", entries.into()));
    }
    let id_len: u64 = if version < 1 { 2 } else { 4 };
    if u64::from(entries).saturating_mul(id_len + 1) > r.remaining() {
        return Err(malformed(
            label,
            format_args!(
                "the property association list claims {entries} entries but has room for fewer"
            ),
        ));
    }
    let assoc_bytes: usize = if flags & 1 == 1 { 2 } else { 1 };
    for _ in 0..entries {
        let _id = if version < 1 {
            u32::from(r.u16()?)
        } else {
            r.u32()?
        };
        let count = r.u8()?;
        r.take(usize::from(count) * assoc_bytes)?;
    }
    Ok(entries.into())
}

/// avif-parse reserves room for `entry_count` entries before reading them.
fn check_iinf(body: &[u8], label: &str) -> Result<(), AppError> {
    let mut unused = Vec::new();
    check_iinf_with_types(body, label, &mut unused)
}

fn check_iinf_with_types(
    body: &[u8],
    label: &str,
    item_types: &mut Vec<(u32, [u8; 4])>,
) -> Result<(), AppError> {
    let mut r = Bytes(body, label);
    let (version, _) = r.full_box()?;
    let count = match version {
        0 => u64::from(r.u16()?),
        1 => u64::from(r.u32()?),
        _ => return Ok(()),
    };
    if count > MAX_ITEMS {
        return Err(too_many(label, "items", count));
    }
    if count.saturating_mul(MIN_INFE_BYTES) > r.remaining() {
        return Err(malformed(
            label,
            format_args!("the item list claims {count} items but has room for fewer"),
        ));
    }
    for entry in children(r.0, label)? {
        if &entry.kind == b"infe" {
            let mut ir = Bytes(entry.body, label);
            let (ver, _) = ir.full_box()?;
            match ver {
                2 => {
                    let id = u32::from(ir.u16()?);
                    let _prot = ir.u16()?;
                    let item_type = ir.kind()?;
                    item_types.push((id, item_type));
                }
                3 => {
                    let id = ir.u32()?;
                    let _prot = ir.u16()?;
                    let item_type = ir.kind()?;
                    item_types.push((id, item_type));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// One `iloc` entry: where an item's bytes are.
struct ItemLocation {
    /// 0: offsets into the file; 1: into `idat`.
    construction_method: u16,
    data_ref_index: u16,
    base_offset: u64,
    /// `(offset, length)` pairs.
    extents: Vec<(u64, u64)>,
}

/// avif-parse reserves room for `item_count` locations before reading them.
fn check_iloc(body: &[u8], label: &str) -> Result<(), AppError> {
    find_location(body, None, label).map(|_| ())
}

/// Walks every `iloc` entry, checking each fits in the box and is stored in
/// the file or in `idat`, and returns the entry for `want` if asked.
///
/// Construction method 2 builds an item out of other items' bytes, which
/// can chain eight deep with many extents apiece: decoders reassemble such a
/// chain at exponential cost. No camera writes it and avif-parse refuses it,
/// so it is refused here before any decoder sees it.
fn find_location(
    body: &[u8],
    want: Option<u32>,
    label: &str,
) -> Result<Option<ItemLocation>, AppError> {
    let mut r = Bytes(body, label);
    let (version, _) = r.full_box()?;
    if version > 2 {
        return Ok(None);
    }
    let sizes = r.u8()?;
    let (offset_size, length_size) = (sizes >> 4, sizes & 0xF);
    let sizes = r.u8()?;
    let base_offset_size = sizes >> 4;
    let index_size = if version == 0 { 0 } else { sizes & 0xF };
    let count = if version < 2 {
        u64::from(r.u16()?)
    } else {
        u64::from(r.u32()?)
    };
    if count > MAX_ITEMS {
        return Err(too_many(label, "item locations", count));
    }
    // item_ID, construction_method (v1/v2), data_reference_index,
    // base_offset and extent_count: the fewest bytes one item can take.
    let id_len = if version < 2 { 2 } else { 4 };
    let method_len = if version == 0 { 0 } else { 2 };
    let min_item = id_len + method_len + 2 + u64::from(base_offset_size) + 2;
    if count.saturating_mul(min_item) > r.remaining() {
        return Err(malformed(
            label,
            format_args!("the item location list claims {count} items but has room for fewer"),
        ));
    }
    let extent_len = u64::from(index_size) + u64::from(offset_size) + u64::from(length_size);
    for _ in 0..count {
        let item_id = if version < 2 {
            u32::from(r.u16()?)
        } else {
            r.u32()?
        };
        let construction_method = if version == 0 { 0 } else { r.u16()? & 0x0F };
        match construction_method {
            0 | 1 => {}
            2 => {
                return Err(AppError::Probe(format!(
                    "Unsupported {label}: item {item_id} is built from other items' data \
                     (`iloc` construction method 2), which ZeroConverter does not read."
                )))
            }
            other => {
                return Err(malformed(
                    label,
                    format_args!("item {item_id} has an unknown storage method ({other})"),
                ))
            }
        }
        let data_ref_index = r.u16()?;
        let base_offset = read_sized_u64(&mut r, base_offset_size)?;
        let extent_count = r.u16()?;
        // With every field size zero an extent takes no bytes, so only one
        // ("the whole file") makes sense.
        if (extent_len == 0 && extent_count > 1)
            || u64::from(extent_count).saturating_mul(extent_len) > r.remaining()
        {
            return Err(malformed(
                label,
                format_args!(
                    "an item location entry claims {extent_count} extents but has room for fewer"
                ),
            ));
        }
        let keep = want == Some(item_id);
        let mut extents = Vec::new();
        for _ in 0..extent_count {
            read_sized_u64(&mut r, index_size)?;
            let offset = read_sized_u64(&mut r, offset_size)?;
            let length = read_sized_u64(&mut r, length_size)?;
            if keep {
                extents.push((offset, length));
            }
        }
        if keep {
            return Ok(Some(ItemLocation {
                construction_method,
                data_ref_index,
                base_offset,
                extents,
            }));
        }
    }
    Ok(None)
}

fn read_sized_u64(r: &mut Bytes<'_, '_>, size: u8) -> Result<u64, AppError> {
    match size {
        0 => Ok(0),
        4 => Ok(u64::from(r.u32()?)),
        8 => r.u64(),
        other => Err(malformed(
            r.1,
            format_args!("invalid `iloc` field size ({other})"),
        )),
    }
}

/// Number of tiles the primary `grid` item declares, from the first four
/// bytes of its payload.
fn read_grid_tiles<R: Read + Seek>(
    iloc_body: &[u8],
    primary_id: u32,
    idat_body: Option<&[u8]>,
    reader: &mut R,
    file_len: u64,
) -> Result<Option<u64>, AppError> {
    let label = "HEIC";
    let Some(loc) = find_location(iloc_body, Some(primary_id), label)? else {
        return Ok(None);
    };
    if loc.data_ref_index != 0 {
        return Ok(None);
    }
    let mut grid_bytes = Vec::new();
    for (extent_offset, extent_length) in loc.extents {
        if grid_bytes.len() >= 4 {
            break;
        }
        if extent_length == 0 {
            continue;
        }
        let to_read = extent_length.min((4 - grid_bytes.len()) as u64) as usize;
        let offset = loc
            .base_offset
            .checked_add(extent_offset)
            .ok_or_else(|| malformed(label, "item location offset overflows"))?;
        if loc.construction_method == 0 {
            let end = offset
                .checked_add(to_read as u64)
                .ok_or_else(|| malformed(label, "item location offset overflows"))?;
            if end > file_len {
                return Err(malformed(label, "item location points past end of file"));
            }
            let mut buf = vec![0u8; to_read];
            reader
                .seek(SeekFrom::Start(offset))
                .map_err(|e| io_error(label, e))?;
            reader
                .read_exact(&mut buf)
                .map_err(|e| io_error(label, e))?;
            grid_bytes.extend_from_slice(&buf);
        } else {
            let Some(idat) = idat_body else {
                return Err(malformed(
                    label,
                    "item location uses `idat` construction without an `idat` box",
                ));
            };
            let slice = usize::try_from(offset)
                .ok()
                .and_then(|start| {
                    start
                        .checked_add(to_read)
                        .and_then(|end| idat.get(start..end))
                })
                .ok_or_else(|| malformed(label, "item location points past end of `idat`"))?;
            grid_bytes.extend_from_slice(slice);
        }
    }
    if grid_bytes.len() >= 4 {
        let rows = u64::from(grid_bytes[2]) + 1;
        let cols = u64::from(grid_bytes[3]) + 1;
        return Ok(Some(rows * cols));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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

    fn hdlr_pict() -> Vec<u8> {
        let mut body = vec![0u8; 4]; // pre_defined
        body.extend_from_slice(b"pict");
        body.extend_from_slice(&[0u8; 12]); // reserved
        body.push(0); // name
        full_box(b"hdlr", 0, 0, &body)
    }

    fn pitm_v0(id: u16) -> Vec<u8> {
        full_box(b"pitm", 0, 0, &id.to_be_bytes())
    }

    fn infe_v2(id: u16, item_type: &[u8; 4]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(item_type);
        full_box(b"infe", 2, 0, &body)
    }

    fn iinf_v0(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut body = u16::try_from(entries.len()).unwrap().to_be_bytes().to_vec();
        for e in entries {
            body.extend_from_slice(e);
        }
        full_box(b"iinf", 0, 0, &body)
    }

    #[test]
    fn sniffs_ftyp_kinds_and_priorities() {
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"avif", &[b"mif1"])),
            Some(IsobmffKind::Avif)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"avis", &[b"avif"])),
            Some(IsobmffKind::Avif)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"mif1", &[b"avif"])),
            Some(IsobmffKind::Avif)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"mif1", &[b"avis", b"heic"])),
            Some(IsobmffKind::Avif)
        );

        for brand in [
            b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
        ] {
            assert_eq!(
                sniff_ftyp_kind(&ftyp(brand, &[])),
                Some(IsobmffKind::Heic),
                "major={brand:?}"
            );
            assert_eq!(
                sniff_ftyp_kind(&ftyp(b"mif1", &[brand])),
                Some(IsobmffKind::Heic),
                "mif1+compat={brand:?}"
            );
            assert!(is_heic(&ftyp(brand, &[])));
            assert!(!is_avif(&ftyp(brand, &[])));
        }

        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"mif1", &[b"miaf"])),
            Some(IsobmffKind::GenericHeif)
        );
        // AVIF profile brands name AV1 too.
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"mif1", &[b"miaf", b"MA1B"])),
            Some(IsobmffKind::Avif)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"msf1", &[])),
            Some(IsobmffKind::GenericHeif)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"M4A ", &[b"isom"])),
            Some(IsobmffKind::M4a)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"M4B ", &[b"isom"])),
            Some(IsobmffKind::M4a)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"qt  ", &[b"qt  "])),
            Some(IsobmffKind::Mov)
        );
        assert_eq!(
            sniff_ftyp_kind(&ftyp(b"isom", &[b"iso2"])),
            Some(IsobmffKind::Mp4)
        );
        assert!(is_avif(&ftyp(b"avif", &[])));
        assert!(!is_heic(&ftyp(b"avif", &[])));

        // Bounds checks on ftyp_size
        assert_eq!(sniff_ftyp_kind(b"\0\0\0\x0bftypheic"), None);
        assert_eq!(sniff_ftyp_kind(b"\0\0\0\x08ftypheic"), None);
        // ftyp_size == 0 uses header length
        assert_eq!(
            sniff_ftyp_kind(b"\0\0\0\0ftypmif1\0\0\0\0heic"),
            Some(IsobmffKind::Heic)
        );
        // Trailing bytes beyond ftyp_size are ignored
        assert_eq!(
            sniff_ftyp_kind(b"\0\0\0\x10ftypmif1\0\0\0\0heic"),
            Some(IsobmffKind::GenericHeif)
        );
    }

    #[test]
    fn inspect_heic_checks_prem_direction_and_iref_bounds() {
        let make_with_iref = |iref_box: Vec<u8>| {
            let mut meta_children = Vec::new();
            meta_children.extend(hdlr_pict());
            meta_children.extend(pitm_v0(1));
            meta_children.extend(iref_box);
            let mut file = ftyp(b"heic", &[b"mif1"]);
            file.extend(full_box(b"meta", 0, 0, &meta_children));
            file
        };

        // Valid v0 `prem` with from_item_id == primary_id (1) -> to_item_id (2)
        let mut prem_body = Vec::new();
        prem_body.extend_from_slice(&1u16.to_be_bytes());
        prem_body.extend_from_slice(&1u16.to_be_bytes());
        prem_body.extend_from_slice(&2u16.to_be_bytes());
        let file = make_with_iref(full_box(b"iref", 0, 0, &be_box(b"prem", &prem_body)));
        let info = inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert!(info.has_meta);
        assert_eq!(info.meta_handler, Some(*b"pict"));
        assert!(info.has_pitm);
        assert!(info.premultiplied_alpha);

        // `prem` with to == primary_id (from=2, to=1) must NOT trigger premultiplied_alpha
        let mut reverse_prem = Vec::new();
        reverse_prem.extend_from_slice(&2u16.to_be_bytes());
        reverse_prem.extend_from_slice(&1u16.to_be_bytes());
        reverse_prem.extend_from_slice(&1u16.to_be_bytes());
        let file = make_with_iref(full_box(b"iref", 0, 0, &be_box(b"prem", &reverse_prem)));
        let info = inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert!(!info.premultiplied_alpha);

        // Valid v1 `prem` with 32-bit item IDs
        let mut prem_v1 = Vec::new();
        prem_v1.extend_from_slice(&1u32.to_be_bytes());
        prem_v1.extend_from_slice(&1u16.to_be_bytes());
        prem_v1.extend_from_slice(&2u32.to_be_bytes());
        let file = make_with_iref(full_box(b"iref", 1, 0, &be_box(b"prem", &prem_v1)));
        let info = inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert!(info.premultiplied_alpha);

        // `iref` version > 1 is refused
        let file = make_with_iref(full_box(b"iref", 2, 0, &[]));
        assert!(inspect_heic(&mut Cursor::new(&file), file.len() as u64).is_err());

        // `iref` reference_count overflowing remaining payload is refused
        let mut bad_prem = Vec::new();
        bad_prem.extend_from_slice(&1u16.to_be_bytes());
        bad_prem.extend_from_slice(&50u16.to_be_bytes());
        bad_prem.extend_from_slice(&2u16.to_be_bytes());
        let file = make_with_iref(full_box(b"iref", 0, 0, &be_box(b"prem", &bad_prem)));
        assert!(inspect_heic(&mut Cursor::new(&file), file.len() as u64).is_err());
    }

    #[test]
    fn inspect_heic_rejects_oversized_meta_and_records_sequence_and_moov() {
        // Claim a `meta` box larger than MAX_META_BYTES inside a huge fake file_len
        let mut file = ftyp(b"heic", &[]);
        let claimed = (MAX_META_BYTES + 100) as u32 + 8;
        file.extend_from_slice(&claimed.to_be_bytes());
        file.extend_from_slice(b"meta");
        let err = inspect_heic(&mut Cursor::new(&file), u64::from(claimed) + 64).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("metadata box")),
            "unexpected error: {err:?}"
        );

        // Sequence brand (`msf1` + `hevc`) and `moov` box are detected
        let mut seq = ftyp(b"msf1", &[b"hevc"]);
        seq.extend(be_box(b"moov", &[]));
        let info = inspect_heic(&mut Cursor::new(&seq), seq.len() as u64).unwrap();
        assert!(info.has_sequence_brand);
        assert!(info.has_moov);
        assert!(!info.has_meta);
    }

    #[test]
    fn inspect_heic_reads_grid_tiles_from_idat_and_file_iloc() {
        // 1) grid payload in `idat` (iloc v1 construction_method=1)
        let grid_payload = [
            0u8, 0, // version, flags
            63, 64, // rows_minus_one=63 (64), cols_minus_one=64 (65) => 4160 tiles
            0, 64, 0, 64, // width, height
        ];
        let mut iloc_body = vec![
            0x44, 0x00, // offset_size=4, length_size=4, base_offset_size=0, index_size=0
            0, 1, // item_count = 1
            0, 1, // item_id = 1
            0, 1, // construction_method = 1 (idat)
            0, 0, // data_reference_index = 0
            0, 1, // extent_count = 1
        ];
        iloc_body.extend_from_slice(&0u32.to_be_bytes());
        iloc_body.extend_from_slice(&(grid_payload.len() as u32).to_be_bytes());

        let mut meta_children = Vec::new();
        meta_children.extend(hdlr_pict());
        meta_children.extend(pitm_v0(1));
        meta_children.extend(iinf_v0(&[infe_v2(1, b"grid")]));
        meta_children.extend(full_box(b"iloc", 1, 0, &iloc_body));
        meta_children.extend(be_box(b"idat", &grid_payload));
        let mut file = ftyp(b"heic", &[b"mif1"]);
        file.extend(full_box(b"meta", 0, 0, &meta_children));

        let info = inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert_eq!(info.grid_tiles, Some(64 * 65));
        assert!(info.grid_tiles.unwrap() > MAX_GRID_TILES);

        // 2) grid payload in `mdat` (iloc v0 construction_method=0)
        let grid_payload_2 = [0u8, 0, 1, 2, 0, 32, 0, 32]; // 2 x 3 = 6 tiles
        let ftyp_bytes = ftyp(b"heic", &[b"mif1"]);
        let mut iloc_v0 = vec![
            0x44, 0x00, // offset_size=4, length_size=4
            0, 1, // item_count = 1
            0, 1, // item_id = 1
            0, 0, // data_reference_index = 0
            0, 1, // extent_count = 1
            0, 0, 0, 0, // placeholder offset
        ];
        iloc_v0.extend_from_slice(&(grid_payload_2.len() as u32).to_be_bytes());
        let mut meta_pre = Vec::new();
        meta_pre.extend(hdlr_pict());
        meta_pre.extend(pitm_v0(1));
        meta_pre.extend(iinf_v0(&[infe_v2(1, b"grid")]));
        meta_pre.extend(full_box(b"iloc", 0, 0, &iloc_v0));
        let meta_box_len = 8 + 4 + meta_pre.len();
        let mdat_payload_offset = (ftyp_bytes.len() + meta_box_len + 8) as u32;
        let iloc_len = iloc_v0.len();
        iloc_v0[iloc_len - 8..iloc_len - 4].copy_from_slice(&mdat_payload_offset.to_be_bytes());

        let mut meta_real = Vec::new();
        meta_real.extend(hdlr_pict());
        meta_real.extend(pitm_v0(1));
        meta_real.extend(iinf_v0(&[infe_v2(1, b"grid")]));
        meta_real.extend(full_box(b"iloc", 0, 0, &iloc_v0));
        let mut file2 = ftyp_bytes;
        file2.extend(full_box(b"meta", 0, 0, &meta_real));
        file2.extend(be_box(b"mdat", &grid_payload_2));

        let info2 = inspect_heic(&mut Cursor::new(&file2), file2.len() as u64).unwrap();
        assert_eq!(info2.grid_tiles, Some(6));
    }

    #[test]
    fn iloc_and_iinf_walks_refuse_items_built_from_items_and_overlong_lists() {
        let file_with = |meta_child: Vec<u8>| {
            let mut meta = hdlr_pict();
            meta.extend(pitm_v0(1));
            meta.extend(meta_child);
            let mut file = ftyp(b"heic", &[b"mif1"]);
            file.extend(full_box(b"meta", 0, 0, &meta));
            file
        };
        // iloc v1, one item, one 8-byte extent, stored with `method`.
        let iloc_v1 = |method: u8| {
            let mut body = vec![0x44, 0x00, 0, 1, 0, 1, 0, method, 0, 0, 0, 1];
            body.extend([0u8; 8]);
            full_box(b"iloc", 1, 0, &body)
        };
        for (method, expected) in [(2, "construction method 2"), (3, "unknown storage method")] {
            let file = file_with(iloc_v1(method));
            for err in [
                inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap_err(),
                inspect(&mut Cursor::new(&file), file.len() as u64).unwrap_err(),
            ] {
                assert!(
                    matches!(&err, AppError::Probe(m) if m.contains(expected)),
                    "unexpected error: {err:?}"
                );
            }
        }
        let file = file_with(iloc_v1(1));
        inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap();

        // An item list longer than MAX_ITEMS is refused before it is walked.
        let mut iinf = 20_000u16.to_be_bytes().to_vec();
        iinf.resize(2 + 20_000 * MIN_INFE_BYTES as usize, 0);
        let file = file_with(full_box(b"iinf", 0, 0, &iinf));
        let err = inspect_heic(&mut Cursor::new(&file), file.len() as u64).unwrap_err();
        assert!(
            matches!(&err, AppError::Probe(m) if m.contains("20000 items")),
            "unexpected error: {err:?}"
        );
    }
}
