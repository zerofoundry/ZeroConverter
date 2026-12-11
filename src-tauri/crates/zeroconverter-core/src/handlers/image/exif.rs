// The source photo's EXIF (date taken, GPS, camera), carried into outputs
// that can hold it. The decoders already turned the pixels upright, so the
// copied block says Orientation 1, and its thumbnail (stored the old way
// round) is unlinked. A block that cannot be read safely is dropped.
use super::formats;
use std::path::Path;

/// The EXIF block (TIFF bytes) of `path`, ready for an upright output, or
/// `None` when the file has none, its format is not read for EXIF, or the
/// block is malformed.
pub fn source_exif(path: &Path) -> Option<Vec<u8>> {
    use image::ImageFormat;
    let tiff = match formats::sniff_file(path)?.descriptor.id {
        "jpg" => formats::raster::exif(path, ImageFormat::Jpeg),
        "png" => formats::raster::exif(path, ImageFormat::Png),
        "webp" => formats::raster::exif(path, ImageFormat::WebP),
        #[cfg(feature = "heic")]
        "heic" => formats::heic::exif(path),
        _ => None,
    }?;
    upright(tiff)
}

/// Sets every IFD0 Orientation tag to 1 and unlinks IFD1 (the thumbnail),
/// in place. `None` when IFD0 is out of bounds or Orientation is not the one
/// SHORT it must be: such a block is dropped rather than copied with a
/// rotation the pixels no longer need.
pub(crate) fn upright(mut tiff: Vec<u8>) -> Option<Vec<u8>> {
    let le = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |b: &[u8], i: usize| -> Option<u16> {
        let s: [u8; 2] = b.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    };
    let u32_at = |b: &[u8], i: usize| -> Option<u32> {
        let s: [u8; 4] = b.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    };
    let ifd0 = usize::try_from(u32_at(&tiff, 4)?).ok()?;
    let count = usize::from(u16_at(&tiff, ifd0)?);
    let next = ifd0.checked_add(2 + count * 12)?;
    u32_at(&tiff, next)?; // the whole IFD0 is inside the block
    let one = if le {
        1u16.to_le_bytes()
    } else {
        1u16.to_be_bytes()
    };
    for entry in (0..count).map(|i| ifd0 + 2 + i * 12) {
        if u16_at(&tiff, entry)? != 0x0112 {
            continue;
        }
        // SHORT (3), one value, stored in the entry itself.
        if u16_at(&tiff, entry + 2)? != 3 || u32_at(&tiff, entry + 4)? != 1 {
            return None;
        }
        tiff[entry + 8..entry + 10].copy_from_slice(&one);
    }
    tiff[next..next + 4].fill(0);
    Some(tiff)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IFD0 with Orientation `value` and a link to an IFD1 at the end.
    fn block(le: bool, orientation_type: u16, value: u16) -> Vec<u8> {
        let w16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut b = if le {
            b"II*\0".to_vec()
        } else {
            b"MM\0*".to_vec()
        };
        b.extend_from_slice(&w32(8));
        b.extend_from_slice(&w16(2));
        // Make (ASCII, 4 bytes inline), then Orientation.
        b.extend_from_slice(&w16(0x010F));
        b.extend_from_slice(&w16(2));
        b.extend_from_slice(&w32(4));
        b.extend_from_slice(b"Cam\0");
        b.extend_from_slice(&w16(0x0112));
        b.extend_from_slice(&w16(orientation_type));
        b.extend_from_slice(&w32(1));
        b.extend_from_slice(&w16(value));
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&w32(38)); // IFD1 right after
        b.extend_from_slice(&w16(0)); // empty IFD1
        b.extend_from_slice(&w32(0));
        b
    }

    #[test]
    fn orientation_becomes_one_and_the_thumbnail_is_unlinked() {
        for le in [true, false] {
            let out = upright(block(le, 3, 6)).unwrap();
            assert_eq!(
                image::metadata::Orientation::from_exif_chunk(&out),
                Some(image::metadata::Orientation::NoTransforms)
            );
            assert_eq!(&out[34..38], &[0; 4], "IFD1 unlinked");
            assert_eq!(&out[18..22], b"Cam\0", "other tags untouched");
        }
    }

    #[test]
    fn unreadable_blocks_are_dropped() {
        assert!(upright(block(true, 4, 6)).is_none(), "LONG orientation");
        let mut cut = block(true, 3, 6);
        cut.truncate(30);
        assert!(upright(cut).is_none());
        assert!(upright(b"Exif\0\0II*\0".to_vec()).is_none());
        let mut far = block(false, 3, 6);
        far[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(upright(far).is_none());
    }
}
