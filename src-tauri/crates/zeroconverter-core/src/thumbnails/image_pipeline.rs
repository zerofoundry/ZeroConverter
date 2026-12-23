use crate::app_error::AppError;
use std::io::Cursor;
use std::path::Path;

/// Called after the router checks the preview pixel limit.
pub(super) fn process_image(
    source_path: &Path,
    requested_size: u32,
) -> Result<(Vec<u8>, u32, u32), AppError> {
    // Decoded the way conversion decodes it: the module the content names,
    // with its EXIF orientation applied, so the preview shows the output.
    let mut img = crate::handlers::image::formats::decode_file(source_path)?;
    crate::handlers::image::formats::hdr::to_display_if_hdr(source_path, &mut img)?;

    let resized = img.thumbnail(requested_size, requested_size);
    let width = resized.width();
    let height = resized.height();

    let mut buffer = Cursor::new(Vec::new());
    resized
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|e| AppError::Execute(format!("Failed to encode PNG thumbnail: {}", e)))?;

    Ok((buffer.into_inner(), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(png: &[u8]) -> image::RgbaImage {
        image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .expect("a PNG preview")
            .to_rgba8()
    }

    /// A phone photo stored landscape with Orientation 6 is shown portrait,
    /// as conversion writes it: the stored top-left (red) ends up top-right.
    #[test]
    fn preview_applies_exif_orientation() {
        let input = crate::test_utils::create_oriented_jpg(6);
        let (png, width, height) = process_image(input.path(), 32).unwrap();
        assert_eq!((width, height), (16, 32));
        let img = preview(&png);
        assert_eq!(img.dimensions(), (16, 32));
        let red = |p: &image::Rgba<u8>| p[0] > 200 && p[2] < 60;
        assert!(red(img.get_pixel(13, 2)), "top-right is red");
        assert!(!red(img.get_pixel(2, 2)), "top-left is blue");
    }

    /// Formats the `image` crate cannot open by itself (PSD here) get a
    /// preview through their format module, whatever the file is called.
    #[test]
    fn preview_reads_module_formats_by_content() {
        let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
        psd.extend_from_slice(&1u32.to_be_bytes()); // height
        psd.extend_from_slice(&2u32.to_be_bytes()); // width
        psd.extend_from_slice(&[0, 8, 0, 3]); // 8-bit RGB
        psd.extend_from_slice(&[0; 12]); // three empty sections
        psd.extend_from_slice(&[0, 0]); // raw composite
        psd.extend_from_slice(&[255, 0, 0, 0, 0, 255]); // R, G, B planes
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("layers.bin");
        std::fs::write(&input, psd).unwrap();
        let (png, width, height) = process_image(&input, 2).unwrap();
        assert_eq!((width, height), (2, 1));
        let img = preview(&png);
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 0, 255, 255]);
    }

    #[cfg(feature = "heic")]
    fn heic_box<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        let pos = bytes
            .windows(4)
            .position(|w| w == kind)
            .expect("box kind in HEIC_FIXTURE");
        let start = pos - 4;
        let len = u32::from_be_bytes(bytes[start..pos].try_into().unwrap()) as usize;
        &bytes[start..start + len]
    }

    #[cfg(feature = "heic")]
    fn make_be_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(8 + body.len())
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[cfg(feature = "heic")]
    fn make_full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut fb = Vec::with_capacity(4 + body.len());
        fb.push(version);
        fb.extend_from_slice(&flags.to_be_bytes()[1..4]);
        fb.extend_from_slice(body);
        make_be_box(kind, &fb)
    }

    /// Builds a 2x2 tiled (`28x24`) HEIC with container `irot=1` (90 CCW -> `24x28`)
    /// plus an Exif item declaring Orientation=6 (must not double-rotate).
    #[cfg(feature = "heic")]
    fn build_tiled_oriented_heic() -> Vec<u8> {
        let fixture = crate::handlers::image::formats::heic::tests::HEIC_FIXTURE;
        let hvcc = heic_box(fixture, b"hvcC");
        let mdat_payload = &heic_box(fixture, b"mdat")[8..];

        let mut ftyp_body = b"heic\0\0\0\0mif1".to_vec();
        let ftyp = make_be_box(b"ftyp", &ftyp_body);
        ftyp_body.clear();

        let mut hdlr_body = vec![0u8; 4];
        hdlr_body.extend_from_slice(b"pict");
        hdlr_body.extend_from_slice(&[0u8; 13]);
        let hdlr = make_full_box(b"hdlr", 0, 0, &hdlr_body);
        let pitm = make_full_box(b"pitm", 0, 0, &1u16.to_be_bytes());

        // Items: 1 = grid, 2..=5 = 16x16 tiles, 6 = Exif Orientation=6
        let mut iinf_body = 6u16.to_be_bytes().to_vec();
        for (id, kind) in [
            (1u16, *b"grid"),
            (2, *b"hvc1"),
            (3, *b"hvc1"),
            (4, *b"hvc1"),
            (5, *b"hvc1"),
            (6, *b"Exif"),
        ] {
            let mut infe = Vec::new();
            infe.extend_from_slice(&id.to_be_bytes());
            infe.extend_from_slice(&0u16.to_be_bytes());
            infe.extend_from_slice(&kind);
            iinf_body.extend_from_slice(&make_full_box(b"infe", 2, 0, &infe));
        }
        let iinf = make_full_box(b"iinf", 0, 0, &iinf_body);

        let ispe = |w: u32, h: u32| {
            let mut b = Vec::new();
            b.extend_from_slice(&w.to_be_bytes());
            b.extend_from_slice(&h.to_be_bytes());
            make_full_box(b"ispe", 0, 0, &b)
        };
        let grid_ispe = ispe(28, 24);
        let irot = make_be_box(b"irot", &[1u8]); // 90 CCW -> 24x28
        let tile_ispe = ispe(16, 16);

        // ipco indices (1-based): 1=grid_ispe, 2=irot, 3=tile_ispe, 4=hvcc
        let mut ipco_body = Vec::new();
        ipco_body.extend_from_slice(&grid_ispe);
        ipco_body.extend_from_slice(&irot);
        ipco_body.extend_from_slice(&tile_ispe);
        ipco_body.extend_from_slice(hvcc);
        let ipco = make_be_box(b"ipco", &ipco_body);

        let mut ipma_body = 5u32.to_be_bytes().to_vec();
        // Item 1 (grid) -> (1, non-essential), (2, essential irot)
        ipma_body.extend_from_slice(&1u16.to_be_bytes());
        ipma_body.push(2);
        ipma_body.push(1);
        ipma_body.push(0x80 | 2);
        // Items 2..=5 (tiles) -> (3, non-essential tile_ispe), (4, essential hvcC)
        for id in 2u16..=5 {
            ipma_body.extend_from_slice(&id.to_be_bytes());
            ipma_body.push(2);
            ipma_body.push(3);
            ipma_body.push(0x80 | 4);
        }
        let ipma = make_full_box(b"ipma", 0, 0, &ipma_body);
        let mut iprp_body = ipco;
        iprp_body.extend_from_slice(&ipma);
        let iprp = make_be_box(b"iprp", &iprp_body);

        let iref_entry = |kind: &[u8; 4], from: u16, tos: &[u16]| {
            let mut b = from.to_be_bytes().to_vec();
            b.extend_from_slice(&(tos.len() as u16).to_be_bytes());
            for to in tos {
                b.extend_from_slice(&to.to_be_bytes());
            }
            make_be_box(kind, &b)
        };
        let mut iref_body = iref_entry(b"dimg", 1, &[2, 3, 4, 5]);
        iref_body.extend_from_slice(&iref_entry(b"cdsc", 6, &[1]));
        let iref = make_full_box(b"iref", 0, 0, &iref_body);

        let grid_payload: Vec<u8> = vec![
            0, 1, // version=0, flags=1 (32-bit dims)
            1, 1, // 2x2 grid
            0, 0, 0, 28, // output_width = 28
            0, 0, 0, 24, // output_height = 24
        ];
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut exif_payload = 6u32.to_be_bytes().to_vec();
        exif_payload.extend_from_slice(b"Exif\0\0");
        exif_payload.extend_from_slice(&tiff);

        let payloads: [(u16, &[u8]); 6] = [
            (1, &grid_payload),
            (2, mdat_payload),
            (3, mdat_payload),
            (4, mdat_payload),
            (5, mdat_payload),
            (6, &exif_payload),
        ];

        let build_iloc = |entries: &[(u16, u32, u32)]| {
            let mut b = vec![0x44, 0x00];
            b.extend_from_slice(&(entries.len() as u16).to_be_bytes());
            for &(id, off, len) in entries {
                b.extend_from_slice(&id.to_be_bytes());
                b.extend_from_slice(&0u16.to_be_bytes());
                b.extend_from_slice(&1u16.to_be_bytes());
                b.extend_from_slice(&off.to_be_bytes());
                b.extend_from_slice(&len.to_be_bytes());
            }
            make_full_box(b"iloc", 0, 0, &b)
        };

        let dummy_entries: Vec<(u16, u32, u32)> = payloads
            .iter()
            .map(|&(id, p)| (id, 0, p.len() as u32))
            .collect();
        let dummy_iloc = build_iloc(&dummy_entries);
        let meta_body_len =
            4 + hdlr.len() + pitm.len() + iinf.len() + dummy_iloc.len() + iprp.len() + iref.len();
        let mdat_payload_start = ftyp.len() + 8 + meta_body_len + 8;

        let mut real_entries = Vec::new();
        let mut mdat_body = Vec::new();
        for (id, p) in payloads {
            let off = (mdat_payload_start + mdat_body.len()) as u32;
            real_entries.push((id, off, p.len() as u32));
            mdat_body.extend_from_slice(p);
        }
        let iloc = build_iloc(&real_entries);

        let mut meta_body = hdlr;
        meta_body.extend_from_slice(&pitm);
        meta_body.extend_from_slice(&iinf);
        meta_body.extend_from_slice(&iloc);
        meta_body.extend_from_slice(&iprp);
        meta_body.extend_from_slice(&iref);

        let mut out = ftyp;
        out.extend_from_slice(&make_full_box(b"meta", 0, 0, &meta_body));
        out.extend_from_slice(&make_be_box(b"mdat", &mdat_body));
        out
    }

    #[cfg(feature = "heic")]
    #[test]
    fn preview_decodes_heic_fixture_to_upright_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("photo.heic");
        std::fs::write(
            &input,
            crate::handlers::image::formats::heic::tests::HEIC_FIXTURE,
        )
        .unwrap();

        let (png, width, height) = process_image(&input, 16).unwrap();
        assert_eq!((width, height), (16, 16));
        assert!(!png.is_empty());

        let img = preview(&png);
        assert_eq!(img.dimensions(), (16, 16));
        assert!(img.get_pixel(3, 3).0[0] > 180 && img.get_pixel(3, 3).0[1] < 60);
        assert!(img.get_pixel(12, 3).0[1] > 160 && img.get_pixel(12, 3).0[0] < 60);
        assert!(img.get_pixel(3, 12).0[2] > 180 && img.get_pixel(3, 12).0[0] < 60);
        assert!(img.get_pixel(12, 12).0.iter().all(|&c| c > 200));
    }

    #[cfg(feature = "heic")]
    #[test]
    fn preview_applies_container_orientation_without_double_rotating_tiled_heic() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("tiled_oriented.heic");
        std::fs::write(&input, build_tiled_oriented_heic()).unwrap();

        // 28x24 grid rotated 90 CCW (`irot=1`) -> 24x28 upright; Exif Orientation=6 ignored.
        let (png, width, height) = process_image(&input, 28).unwrap();
        assert_eq!((width, height), (24, 28));
        let img = preview(&png);
        assert_eq!(img.dimensions(), (24, 28));
        assert!(img.as_raw().iter().any(|&b| b != 0));

        // Downscaling preserves upright 24:28 -> 12:14 aspect ratio.
        let (scaled_png, sw, sh) = process_image(&input, 14).unwrap();
        assert_eq!((sw, sh), (12, 14));
        assert_eq!(preview(&scaled_png).dimensions(), (12, 14));
    }
}
