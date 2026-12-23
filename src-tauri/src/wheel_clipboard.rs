//! Explicit, synchronous capture. Only owned bytes outlive the clipboard lock.
use crate::core::image_limits::MAX_IMAGE_PIXELS;
use image::{codecs::png::PngDecoder, DynamicImage, ImageDecoder, ImageFormat, Limits, RgbaImage};
use std::{
    fs::File,
    io::{BufWriter, Cursor, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::HGLOBAL,
    Graphics::Gdi::{BI_BITFIELDS, BI_RGB},
    System::{
        DataExchange::{
            CloseClipboard, CountClipboardFormats, GetClipboardData, IsClipboardFormatAvailable,
            OpenClipboard, RegisterClipboardFormatW,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
};
use zero_fs::TempWorkspace;

const MAX_BYTES: usize = 410_000_000;
const INVALID: &str = "The clipboard image is damaged. Copy it again.";
const LARGE: &str = "The clipboard image is too large. Copy a smaller image.";
const UNSUPPORTED: &str = "Unsupported clipboard image. Copy a PNG instead.";

/// Keep this owner until the last reader has closed the input file.
pub(crate) struct Snapshot {
    _workspace: TempWorkspace,
    path: PathBuf,
}

impl Snapshot {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn save(image: DynamicImage, parent: &Path) -> Result<Self, String> {
        let failure = |e| format!("Could not save the temporary clipboard image: {e}");
        let workspace = TempWorkspace::create(parent).map_err(failure)?;
        let path = workspace.path().join("clipboard.png");
        let mut out = BufWriter::new(File::create_new(&path).map_err(failure)?);
        image
            .write_to(&mut out, ImageFormat::Png)
            .map_err(|e| format!("Could not encode the clipboard image: {e}"))?;
        out.flush().map_err(failure)?;
        drop(out);
        Ok(Self {
            _workspace: workspace,
            path,
        })
    }
}

pub(crate) fn capture() -> Result<Snapshot, String> {
    let (format, bytes) = read_clipboard()?;
    let image = decode(format, &bytes)?;
    drop(bytes);
    Snapshot::save(image, &std::env::temp_dir())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    DibV5,
    Dib,
}

// Standard clipboard IDs from WinUser.h (windows-sys exports these under Ole).
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
const CF_HDROP: u32 = 15;
const CF_TEXT: u32 = 1;
const CF_UNICODETEXT: u32 = 13;

fn select(
    png: u32,
    has: impl Fn(u32) -> bool,
    empty: impl FnOnce() -> bool,
) -> Result<(Format, u32), &'static str> {
    for (format, id) in [
        (Format::Png, png),
        (Format::DibV5, CF_DIBV5),
        (Format::Dib, CF_DIB),
    ] {
        if has(id) {
            return Ok((format, id));
        }
    }
    Err(if has(CF_HDROP) {
        "The clipboard contains files. Copy an image instead."
    } else if has(CF_UNICODETEXT) || has(CF_TEXT) {
        "The clipboard contains text. Copy an image instead."
    } else if empty() {
        "The clipboard is empty. Copy an image first."
    } else {
        UNSUPPORTED
    })
}

fn try_open(mut open: impl FnMut() -> bool) -> Result<(), &'static str> {
    for attempt in 0..3 {
        if attempt != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        if open() {
            return Ok(());
        }
    }
    Err("The clipboard is busy. Try again.")
}

fn read_clipboard() -> Result<(Format, Vec<u8>), String> {
    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            // Created only after OpenClipboard succeeds, on this same thread.
            unsafe {
                CloseClipboard();
            }
        }
    }
    struct Locked(HGLOBAL);
    impl Drop for Locked {
        fn drop(&mut self) {
            // Balance GlobalLock before closing. The system owns the handle.
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }

    let png = unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) };
    if png == 0 {
        return Err("Could not register the PNG clipboard format.".into());
    }
    try_open(|| unsafe { OpenClipboard(std::ptr::null_mut()) != 0 })?;
    let _clipboard = Clipboard;
    let (format, id) = select(
        png,
        |id| unsafe { IsClipboardFormatAvailable(id) != 0 },
        || unsafe { CountClipboardFormats() == 0 },
    )?;
    // Only the three HGLOBAL-backed image formats above reach this point.
    let handle = unsafe { GetClipboardData(id) };
    if handle.is_null() {
        return Err(INVALID.into());
    }
    let len = unsafe { GlobalSize(handle) };
    if len == 0 {
        return Err(INVALID.into());
    }
    if len > MAX_BYTES {
        return Err(LARGE.into());
    }
    let ptr = unsafe { GlobalLock(handle) };
    if ptr.is_null() {
        return Err("Could not lock the clipboard image. Copy it again.".into());
    }
    let _lock = Locked(handle);
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| LARGE)?;
    // GlobalSize bounds the locked allocation. No borrowed slice escapes.
    bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) });
    Ok((format, bytes))
}

fn check_size(w: u32, h: u32) -> Result<(), &'static str> {
    if w == 0 || h == 0 {
        return Err(INVALID);
    }
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return Err(LARGE);
    }
    Ok(())
}

// The decoder can finish a frame before IEND. Walk chunk boundaries because
// GlobalSize may include allocation padding after the actual PNG.
fn check_png_end(mut chunks: &[u8]) -> Result<(), &'static str> {
    while chunks.len() >= 12 {
        if chunks.starts_with(b"\0\0\0\0IEND\xaeB\x60\x82") {
            return Ok(());
        }
        let len = u32::from_be_bytes(chunks[..4].try_into().map_err(|_| INVALID)?) as usize;
        chunks = chunks[12..].get(len..).ok_or(INVALID)?;
    }
    Err(INVALID)
}

fn decode(format: Format, data: &[u8]) -> Result<DynamicImage, &'static str> {
    if format == Format::Png {
        if !data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") || data.len() < 33 {
            return Err(INVALID);
        }
        let width = u32::from_be_bytes(data[16..20].try_into().map_err(|_| INVALID)?);
        let height = u32::from_be_bytes(data[20..24].try_into().map_err(|_| INVALID)?);
        check_size(width, height)?;
        check_png_end(&data[33..])?;
        let decoder =
            PngDecoder::with_limits(Cursor::new(data), Limits::default()).map_err(|_| INVALID)?;
        if decoder.total_bytes() > MAX_BYTES as u64 {
            return Err(LARGE);
        }
        return DynamicImage::from_decoder(decoder).map_err(|_| INVALID);
    }

    // Packed DIB, no file header. Validate the entire layout before allocating.
    let header = if format == Format::DibV5 { 124 } else { 40 };
    let info = data.get(..header).ok_or(INVALID)?;
    let word = |i: usize| u16::from_le_bytes([info[i], info[i + 1]]);
    let dword = |i: usize| u32::from(word(i)) | (u32::from(word(i + 2)) << 16);
    let width = dword(4) as i32;
    let signed_height = dword(8) as i32;
    if dword(0) as usize != header || width <= 0 || word(12) != 1 || dword(32) != 0 {
        return Err(INVALID);
    }
    let height = signed_height.unsigned_abs();
    check_size(width as u32, height)?;
    let bits = word(14);
    let compression = dword(16);
    if format == Format::DibV5 && (dword(112) != 0 || dword(116) != 0) {
        return Err(UNSUPPORTED);
    }
    let alpha = match (format, bits, compression) {
        (_, 24 | 32, BI_RGB) => false,
        (Format::DibV5, 32, BI_BITFIELDS) => {
            if [dword(40), dword(44), dword(48)] != [0xff0000, 0xff00, 0xff]
                || !matches!(dword(52), 0 | 0xff000000)
            {
                return Err(UNSUPPORTED);
            }
            dword(52) != 0
        }
        _ => return Err(UNSUPPORTED),
    };

    // The pixel cap bounds even a padded row to four bytes per pixel.
    let step = usize::from(bits / 8);
    let stride = (width as usize * step + 3) & !3;
    let size = stride * height as usize;
    if dword(20) != 0 && dword(20) as usize != size {
        return Err(INVALID);
    }
    // Windows can repeat the colour masks between a V5 header and the pixels
    // when it makes the V5 form itself from an older one.
    let masks = &info[40..52.min(header)];
    let start = if alpha && data.get(header..header + 12) == Some(masks) {
        header + 12
    } else {
        header
    };
    let pixels = data
        .get(start..start + size)
        .or_else(|| data.get(header..header + size))
        .ok_or(INVALID)?;
    // An alpha channel of only zeros means "not filled in": nobody copies a
    // fully invisible picture.
    let alpha = alpha && pixels.chunks_exact(4).any(|p| p[3] != 0);
    let mut out = RgbaImage::new(width as u32, height);
    for (y, row) in out.rows_mut().enumerate() {
        let source = if signed_height < 0 {
            y
        } else {
            height as usize - 1 - y
        };
        let start = source * stride;
        for (dst, src) in row.zip(pixels[start..start + stride].chunks_exact(step)) {
            // BI_RGB's fourth byte is padding, even if it happens to be nonzero.
            *dst = image::Rgba([src[2], src[1], src[0], if alpha { src[3] } else { 255 }]);
        }
    }
    Ok(DynamicImage::ImageRgba8(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dib(v5: bool, bits: u16, height: i32) -> Vec<u8> {
        let size: u32 = if v5 { 124 } else { 40 };
        let mut bytes = vec![0; size as usize];
        bytes[..4].copy_from_slice(&size.to_le_bytes());
        bytes[4] = 1;
        bytes[8..12].copy_from_slice(&height.to_le_bytes());
        bytes[12] = 1;
        bytes[14..16].copy_from_slice(&bits.to_le_bytes());
        if v5 {
            bytes[16] = 3;
            for i in [42, 45, 48, 55] {
                bytes[i] = 255;
            }
        }
        bytes.extend([3, 2, 1, 0, 6, 5, 4, 128]);
        bytes
    }

    fn png() -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        decode(Format::DibV5, &dib(true, 32, -2))
            .unwrap()
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn prefers_png_then_v5_then_dib_without_retrying_bad_data() {
        let choose = |ids: &[u32]| select(50000, |id| ids.contains(&id), || ids.is_empty());
        let (first, _) = choose(&[CF_DIB, CF_DIBV5, 50000]).unwrap();
        assert_eq!(first, Format::Png);
        assert!(decode(first, &dib(false, 24, 2)).is_err());
        assert_eq!(choose(&[CF_DIB, CF_DIBV5]).unwrap().0, Format::DibV5);
        assert_eq!(choose(&[CF_DIB]).unwrap().0, Format::Dib);
        assert!(choose(&[]).unwrap_err().contains("empty"));
        assert!(choose(&[CF_TEXT]).unwrap_err().contains("text"));
        assert!(choose(&[CF_HDROP]).unwrap_err().contains("files"));
        assert_eq!(choose(&[1234]), Err(UNSUPPORTED));
    }

    #[test]
    fn retries_only_three_times() {
        for success in [1, 3, 4] {
            let mut calls = 0;
            let result = try_open(|| {
                calls += 1;
                calls == success
            });
            assert_eq!(calls, success.min(3));
            assert_eq!(result.is_ok(), success <= 3);
        }
    }

    #[test]
    fn bottom_up_rgb_ignores_padding_and_reserved_byte() {
        for bits in [24, 32] {
            let image = decode(Format::Dib, &dib(false, bits, 2)).unwrap();
            assert_eq!(image.as_bytes(), &[4, 5, 6, 255, 1, 2, 3, 255]);
        }
    }

    #[test]
    fn top_down_v5_and_png_keep_straight_alpha_until_snapshot_drops() {
        let root = TempWorkspace::create(&std::env::temp_dir()).unwrap();
        let mut bytes = png();
        let image = decode(Format::Png, &bytes).unwrap();
        bytes.fill(0);
        let first = Snapshot::save(image.clone(), root.path()).unwrap();
        let second = Snapshot::save(image, root.path()).unwrap();
        let path = first.path().to_owned();
        assert_eq!(
            image::open(&path).unwrap().as_bytes(),
            &[1, 2, 3, 0, 4, 5, 6, 128]
        );
        drop(first);
        assert!(!path.parent().unwrap().exists());
        assert!(second.path().is_file());
        drop(second);
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn v5_made_by_windows_from_an_older_bitmap_is_opaque_and_in_place() {
        let mut bytes = dib(true, 32, -2);
        *bytes.last_mut().unwrap() = 0; // no alpha anywhere
        let expected = [1, 2, 3, 255, 4, 5, 6, 255];
        let image = decode(Format::DibV5, &bytes).unwrap();
        assert_eq!(image.as_bytes(), &expected);
        let masks = bytes[40..52].to_vec();
        bytes.splice(124..124, masks);
        let image = decode(Format::DibV5, &bytes).unwrap();
        assert_eq!(image.as_bytes(), &expected);
    }

    #[test]
    fn rejects_damaged_layouts_before_reading_pixels() {
        for (format, bytes) in [
            (Format::Dib, dib(false, 24, 2)),
            (Format::DibV5, dib(true, 32, -2)),
        ] {
            for end in 0..bytes.len() {
                assert!(decode(format, &bytes[..end]).is_err());
            }
            for i in [0, 12, 14, 16, 20, 32] {
                let mut bad = bytes.clone();
                bad[i] ^= 1;
                assert!(decode(format, &bad).is_err());
            }
        }
        for i in [40, 52, 112, 116] {
            let mut bad = dib(true, 32, -2);
            bad[i] = 1;
            assert!(decode(Format::DibV5, &bad).is_err());
        }
        let mut bytes = png();
        for end in 0..bytes.len() {
            assert!(decode(Format::Png, &bytes[..end]).is_err());
        }
        bytes.extend([0; 8]);
        assert!(decode(Format::Png, &bytes).is_ok());
    }

    #[test]
    fn rejects_oversize_headers_before_decoding() {
        assert!(check_size(10_000, 10_000).is_ok());
        assert_eq!(check_size(0, 1), Err(INVALID));
        let mut bytes = png();
        bytes[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(decode(Format::Png, &bytes).unwrap_err(), LARGE);
        for height in [100_000_001, i32::MIN] {
            assert_eq!(
                decode(Format::Dib, &dib(false, 32, height)).unwrap_err(),
                LARGE
            );
        }
    }
}
