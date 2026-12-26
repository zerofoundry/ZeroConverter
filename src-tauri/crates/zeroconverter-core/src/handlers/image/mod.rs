use crate::app_error::AppError;
use crate::conversion::options::OptionSpec;
use crate::conversion::traits::{ConverterHandler, ExecContext};
use crate::conversion::types::{
    ConversionCapability, ConversionRequest, ConversionResult, FormatDescriptor, InputFormat,
    OutputFormat,
};
use std::path::Path;

pub mod execute;
pub mod exif;
pub mod formats;
pub mod options;
mod pdf;
pub mod probe;
pub mod svg;
pub mod validate;

pub use pdf::{images_to_pdf, validate_pdf_inputs};

/// Image routes that are not raster format modules: SVG is rasterized at a
/// target size, PDF accepts one or more ordered raster pages, and video containers
/// (`mp4`, `mkv`, `mov`, `webm`) accept animated or static GIF input through
/// FFmpeg so `MP4 → GIF → MP4/WebM` round-trips cleanly.
pub static SPECIAL_FORMATS: &[FormatDescriptor] = &[
    FormatDescriptor {
        id: "svg",
        canonical_extension: "svg",
        aliases: &[],
        can_read: true,
        can_write: false,
    },
    FormatDescriptor {
        id: "pdf",
        canonical_extension: "pdf",
        aliases: &[],
        can_read: false,
        can_write: true,
    },
    FormatDescriptor {
        id: "mp4",
        canonical_extension: "mp4",
        aliases: &["m4v"],
        can_read: false,
        can_write: true,
    },
    FormatDescriptor {
        id: "mkv",
        canonical_extension: "mkv",
        aliases: &[],
        can_read: false,
        can_write: true,
    },
    FormatDescriptor {
        id: "mov",
        canonical_extension: "mov",
        aliases: &[],
        can_read: false,
        can_write: true,
    },
    FormatDescriptor {
        id: "webm",
        canonical_extension: "webm",
        aliases: &[],
        can_read: false,
        can_write: true,
    },
];

/// True when `target` (id or alias) names a video container written via FFmpeg.
pub(crate) fn is_video_target(target: &str) -> bool {
    matches!(
        target.to_ascii_lowercase().as_str(),
        "mp4" | "m4v" | "mkv" | "mov" | "webm"
    )
}

/// Whether a readable format may be converted to a writable one: the one
/// rule behind both `capabilities` and `validate`, so the engine never
/// advertises a route it then refuses. Takes canonical format ids.
/// - Video containers (`mp4`, `mkv`, `mov`, `webm`): GIF input only.
/// - SVG to PDF: the vector-to-PDF contract is not specified yet.
/// - ICO to ICO: the decoder keeps only the largest frame, so a multi-size
///   icon would be flattened to one.
pub(crate) fn route_allowed(input_id: &str, output_id: &str) -> bool {
    if is_video_target(output_id) {
        return input_id == "gif";
    }
    !matches!((input_id, output_id), ("svg", "pdf") | ("ico", "ico"))
}

pub struct ImageConverterHandler;

impl ConverterHandler for ImageConverterHandler {
    fn format_descriptors(&self) -> &'static [FormatDescriptor] {
        formats::all_descriptors()
    }

    // supported_extensions() uses the default trait implementation derived from format_descriptors().

    fn probe(&self, path: &Path) -> Result<InputFormat, AppError> {
        probe::probe_image(path)
    }

    fn capabilities(&self) -> Vec<ConversionCapability> {
        let readable: Vec<_> = self
            .format_descriptors()
            .iter()
            .filter(|d| d.can_read)
            .collect();
        let writable: Vec<_> = self
            .format_descriptors()
            .iter()
            .filter(|d| d.can_write)
            .collect();

        // Every readable format to every writable one, minus the routes
        // `route_allowed` refuses (SVG to PDF, ICO to ICO).
        readable
            .iter()
            .map(|input| ConversionCapability {
                input: InputFormat(input.id.to_string()),
                outputs: writable
                    .iter()
                    .filter(|o| route_allowed(input.id, o.id))
                    .map(|o| OutputFormat(o.id.to_string()))
                    .collect(),
            })
            .collect()
    }

    /// The format's own options (quality, DDS) first, then resize, which
    /// every writable image takes, PDF included. Video targets (from GIF)
    /// expose the video family's container options instead.
    fn output_options(&self, target: &str) -> Vec<&'static OptionSpec> {
        if is_video_target(target) {
            return crate::handlers::video::VideoHandler.output_options(target);
        }
        let own: &[&OptionSpec] = match formats::find(target) {
            Some(module) if module.descriptor.can_write => module.options,
            Some(_) => return Vec::new(),
            None if target.eq_ignore_ascii_case("pdf") => &[],
            None => return Vec::new(),
        };
        own.iter().chain(options::RESIZE.iter()).copied().collect()
    }

    fn needs_ffmpeg(&self, target: &str) -> bool {
        is_video_target(target)
    }

    fn validate(&self, request: &ConversionRequest) -> Result<(), AppError> {
        let path = std::path::Path::new(&request.input_path);
        let input_format = probe::probe_image(path)?;
        validate::validate_image_conversion(request, &input_format)
    }

    fn execute(&self, request: &ConversionRequest) -> Result<ConversionResult, AppError> {
        execute::execute_image_conversion(request)
    }

    fn execute_with(
        &self,
        request: &ConversionRequest,
        ctx: &ExecContext,
    ) -> Result<ConversionResult, AppError> {
        execute::execute_image_conversion_with(request, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::types::find_descriptor;

    #[test]
    fn every_writable_image_declares_options_that_validation_agrees_with() {
        let dir = tempfile::tempdir().unwrap();
        let png_input = dir.path().join("in.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&png_input)
            .unwrap();
        let gif_input = sample_input(dir.path(), "gif");
        let handler = ImageConverterHandler;
        for target in handler.format_descriptors().iter().filter(|d| d.can_write) {
            let specs = handler.output_options(target.id);
            let input = if is_video_target(target.id) {
                assert_eq!(
                    specs.iter().map(|s| s.key).collect::<Vec<_>>(),
                    ["quality", "max_height"],
                    "{} takes video container options",
                    target.id
                );
                &gif_input
            } else {
                assert!(
                    specs.iter().any(|s| s.key == "resize_mode"),
                    "{} takes resize",
                    target.id
                );
                &png_input
            };
            crate::conversion::options::spec_tests::specs_agree_with_validation(
                target.id,
                &specs,
                &|options| {
                    handler.validate(&crate::test_utils::make_request(
                        crate::conversion::types::AssetFamily::Image,
                        input,
                        &dir.path().join("out.bin"),
                        target.id,
                        Some(options),
                    ))
                },
            );
        }
        let keys =
            |t: &str| -> Vec<&str> { handler.output_options(t).iter().map(|s| s.key).collect() };
        assert_eq!(keys("jpg")[0], "quality");
        // WebP: lossless unless asked, quality only when lossy.
        assert_eq!(keys("webp")[..2], ["webp_mode", "quality"]);
        assert_eq!(keys("dds")[..2], ["dds_format", "dds_mipmaps"]);
        assert!(
            !keys("png").contains(&"quality"),
            "PNG has no quality to set"
        );
        assert!(keys("svg").is_empty() && keys("nope").is_empty());
    }

    #[test]
    fn dds_choices_are_the_ones_validation_accepts() {
        use crate::conversion::options::{Control, OptionValue};
        let Control::Choice { values } = options::DDS_FORMAT.control else {
            panic!("DDS compression is a choice")
        };
        let listed: Vec<_> = values
            .iter()
            .map(|v| match v {
                OptionValue::Text(t) => *t,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(listed, options::DDS_FORMATS);
    }

    #[test]
    fn ico_descriptor_supports_input_and_output() {
        let ico_desc =
            find_descriptor(formats::all_descriptors(), "ico").expect("Missing ICO descriptor");
        assert!(ico_desc.can_read, "ICO must be readable (input)");
        assert!(
            ico_desc.can_write,
            "ICO must be writable (basic single-frame output)"
        );
        assert_eq!(ico_desc.canonical_extension, "ico");
    }

    #[test]
    fn pdf_descriptor_is_write_only() {
        let pdf_desc = find_descriptor(SPECIAL_FORMATS, "pdf").expect("Missing PDF descriptor");
        assert!(
            !pdf_desc.can_read,
            "PDF must NOT be readable (no PDF input)"
        );
        assert!(pdf_desc.can_write, "PDF must be writable (output only)");
        assert_eq!(pdf_desc.canonical_extension, "pdf");
        assert!(pdf_desc.aliases.is_empty(), "PDF should have no aliases");
    }

    #[test]
    fn capabilities_expose_pdf_for_all_raster_inputs() {
        use crate::conversion::traits::ConverterHandler;
        let handler = ImageConverterHandler;
        let caps = handler.capabilities();

        // PDF output is available for all readable raster formats, including PSD and QOI.
        for input_id in &[
            "png", "jpg", "webp", "bmp", "tiff", "ico", "gif", "psd", "qoi",
        ] {
            let cap = caps
                .iter()
                .find(|c| c.input.0 == *input_id)
                .unwrap_or_else(|| panic!("Missing capability for {}", input_id));
            assert!(
                cap.outputs.iter().any(|o| o.0 == "pdf"),
                "{} route must include pdf output",
                input_id
            );
        }

        // PDF remains disabled for vector input until its rendering contract is specified.
        {
            let input_id = &"svg";
            let cap = caps
                .iter()
                .find(|c| c.input.0 == *input_id)
                .unwrap_or_else(|| panic!("Missing capability for {}", input_id));
            assert!(
                !cap.outputs.iter().any(|o| o.0 == "pdf"),
                "{} route must NOT include pdf output",
                input_id
            );
        }
    }

    /// A small real file of each readable format, written by the format's
    /// own encoder where it has one.
    fn sample_input(dir: &Path, format: &str) -> std::path::PathBuf {
        let path = dir.join(format!("in.{format}"));
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba([(x * 30) as u8, (y * 30) as u8, 90, 255])
        }));
        let bytes = match format {
            "svg" => br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#.to_vec(),
            #[cfg(feature = "heic")]
            "heic" => formats::heic::tests::HEIC_FIXTURE.to_vec(),
            "jxl" => formats::jxl::tests::JXL_FIXTURE.to_vec(),
            "gif" => {
                let mut out = std::io::Cursor::new(Vec::new());
                img.write_to(&mut out, image::ImageFormat::Gif).unwrap();
                out.into_inner()
            }
            "psd" => {
                let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
                psd.extend_from_slice(&8u32.to_be_bytes());
                psd.extend_from_slice(&8u32.to_be_bytes());
                psd.extend_from_slice(&[0, 8, 0, 3]);
                psd.extend_from_slice(&[0; 14]);
                psd.extend_from_slice(&[128; 3 * 64]);
                psd
            }
            _ => {
                let module = formats::find(format).unwrap_or_else(|| panic!("{format}"));
                let encode = module
                    .encode
                    .unwrap_or_else(|| panic!("{format}: no sample for a read-only format"));
                encode(&img, &options::ImageOptions::default()).unwrap()
            }
        };
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The engine never advertises a route it then refuses: every route in
    /// `capabilities` validates for a real file with default options.
    #[test]
    fn every_advertised_image_route_validates() {
        let dir = tempfile::tempdir().unwrap();
        let handler = ImageConverterHandler;
        for route in handler.capabilities() {
            let input = sample_input(dir.path(), &route.input.0);
            assert_eq!(handler.probe(&input).unwrap().0, route.input.0);
            for output in &route.outputs {
                let request = crate::test_utils::make_request(
                    crate::conversion::types::AssetFamily::Image,
                    &input,
                    &dir.path().join(format!("out.{}", output.0)),
                    &output.0,
                    None,
                );
                if let Err(e) = handler.validate(&request) {
                    panic!(
                        "{} -> {} is advertised but refused: {e}",
                        route.input.0, output.0
                    );
                }
            }
        }
    }

    #[test]
    fn same_format_ico_is_not_advertised() {
        let caps = ImageConverterHandler.capabilities();
        let ico = caps.iter().find(|c| c.input.0 == "ico").expect("ICO input");
        assert!(!ico.outputs.iter().any(|o| o.0 == "ico"));
        assert!(ico.outputs.iter().any(|o| o.0 == "png"));
        assert!(!route_allowed("ico", "ico") && !route_allowed("svg", "pdf"));
        assert!(route_allowed("png", "ico") && route_allowed("ico", "pdf"));
    }

    #[test]
    fn pdf_does_not_appear_as_input_route() {
        use crate::conversion::traits::ConverterHandler;
        let handler = ImageConverterHandler;
        let caps = handler.capabilities();
        assert!(
            !caps.iter().any(|c| c.input.0 == "pdf"),
            "PDF must never appear as an input route (can_read: false)"
        );
    }
}
