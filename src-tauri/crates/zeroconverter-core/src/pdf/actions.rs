//! PDF actions are explicit requests. No command can request overwriting or recycling.
use crate::{
    app_error::AppError,
    conversion::{
        traits::ConverterHandler,
        types::{AssetFamily, ConversionRequest, OutputFormat, LARGE_INPUT_BYTES},
    },
    handlers::image::{self, ImageConverterHandler},
    jobs::JobManager,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_FILES: usize = crate::conversion::grouped::MAX_INPUTS;
const MAX_PAGES: u32 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Images,
    Render,
    Extract,
    Merge,
    Compact,
    Text,
}

#[derive(Serialize)]
pub struct Capabilities {
    pub actions: Vec<Action>,
    pub image_extensions: Vec<&'static str>,
    pub render_formats: Vec<&'static str>,
    pub max_files: usize,
    pub confirm_bytes: u64,
}

fn reader_ready() -> bool {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        super::reader::available()
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        false
    }
}

pub fn capabilities() -> Capabilities {
    let mut actions = vec![Action::Images];
    let mut render_formats = Vec::new();
    if reader_ready() {
        actions.extend([
            Action::Render,
            Action::Extract,
            Action::Merge,
            Action::Compact,
            Action::Text,
        ]);
        render_formats.extend(["png", "jpg", "webp"]);
    }
    let routes = ImageConverterHandler.capabilities();
    let image_extensions = ImageConverterHandler
        .format_descriptors()
        .iter()
        .filter(|d| {
            d.can_read
                && routes
                    .iter()
                    .any(|r| r.input.0 == d.id && r.outputs.iter().any(|o| o.0 == "pdf"))
        })
        .flat_map(|d| std::iter::once(d.canonical_extension).chain(d.aliases.iter().copied()))
        .collect();
    Capabilities {
        actions,
        image_extensions,
        render_formats,
        max_files: MAX_FILES,
        confirm_bytes: LARGE_INPUT_BYTES,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action: Action,
    pub inputs: Vec<PathBuf>,
    pub folder: Option<PathBuf>,
    #[serde(default)]
    pub pages: String,
    pub format: Option<String>,
    pub dpi: Option<u32>,
    #[serde(default)]
    pub confirm_large: bool,
}

fn invalid(message: &str) -> AppError {
    AppError::Validate(message.into())
}

fn page_numbers(input: &str) -> Result<Vec<u32>, AppError> {
    let mut numbers = Vec::new();
    if input.trim().is_empty() {
        return Ok(numbers);
    }
    let error = || invalid("Use ascending page numbers or ranges, such as 1, 3-5.");
    if input.len() > 65536 {
        return Err(error());
    }
    let number = |part: &str| {
        let s = part.trim();
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(error());
        }
        s.parse::<u32>()
            .ok()
            .filter(|v| (1..=MAX_PAGES).contains(v))
            .ok_or_else(error)
    };
    for part in input.split(',') {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (number(a)?, number(b)?);
        if first > last || numbers.last().is_some_and(|&p| p >= first) {
            return Err(error());
        }
        numbers.extend(first..=last);
    }
    Ok(numbers)
}

fn source_size(input: &Path) -> Result<u64, AppError> {
    if !input.is_absolute() || input.to_str().is_none() {
        return Err(invalid("Choose a local file."));
    }
    let m = input.metadata().map_err(|e| AppError::Io(e.to_string()))?;
    if !m.is_file() {
        return Err(invalid("Choose a file instead of a folder."));
    }
    Ok(m.len())
}

/// Before the large-file question: a yes to it could not help this file.
fn check_pdf_size(bytes: u64) -> Result<(), AppError> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if bytes > super::reader::MAX_INPUT_BYTES {
        return Err(invalid("Choose a PDF file up to 256 MiB."));
    }
    let _ = bytes;
    Ok(())
}

#[derive(Serialize)]
pub struct Inspection {
    pub bytes: u64,
    pub page_count: Option<u32>,
}

pub fn inspect(inputs: &[PathBuf], pdf: bool) -> Result<Inspection, AppError> {
    if inputs.is_empty() || inputs.len() > MAX_FILES {
        return Err(invalid("Choose between 1 and 200 inputs."));
    }
    let mut bytes = 0u64;
    for path in inputs {
        let size = source_size(path)?;
        bytes = bytes.saturating_add(size);
        if pdf {
            check_pdf_size(size)?;
        }
        if pdf
            && crate::sniff::try_sniff_file(path).map_err(|e| AppError::Io(e.to_string()))?
                != Some("pdf")
        {
            return Err(invalid("The selection contains a file that is not a PDF."));
        }
    }
    // Never decode a large file before consent. Full validation is repeated under guards.
    if !pdf && bytes <= LARGE_INPUT_BYTES {
        image::validate_pdf_inputs(inputs)?;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    let page_count = if pdf && inputs.len() == 1 && bytes <= LARGE_INPUT_BYTES {
        super::reader::page_count_if_free(&inputs[0])?
    } else {
        None
    };
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let page_count = None;
    Ok(Inspection { bytes, page_count })
}

pub fn submit(manager: &Arc<JobManager>, r: Request) -> Result<String, AppError> {
    submit_checked(manager, r, || Ok(()))
}

/// A caller with a single-use selection can consume it after validation, just
/// before enqueueing. No session lock is needed during file or engine checks.
pub fn submit_checked(
    manager: &Arc<JobManager>,
    r: Request,
    admit: impl FnOnce() -> Result<(), AppError>,
) -> Result<String, AppError> {
    let caps = capabilities();
    if !caps.actions.contains(&r.action) {
        return Err(invalid("This build has no compatible PDF reader."));
    }
    let n = r.inputs.len();
    let valid = match r.action {
        Action::Images => (1..=MAX_FILES).contains(&n),
        Action::Merge => (2..=MAX_FILES).contains(&n),
        _ => n == 1,
    };
    if !valid {
        return Err(invalid("Incorrect number of input files."));
    }
    let input = &r.inputs[0];
    let root = r
        .folder
        .as_deref()
        .or_else(|| input.parent())
        .filter(|p| p.is_absolute() && p.is_dir())
        .and_then(Path::to_str)
        .ok_or_else(|| invalid("Choose an existing output folder."))?;
    let pages = page_numbers(&r.pages)?;
    if (!pages.is_empty() && !matches!(r.action, Action::Render | Action::Extract | Action::Text))
        || (r.action == Action::Extract && pages.is_empty())
    {
        return Err(invalid(
            "Specify the pages to extract only when the action supports a range.",
        ));
    }
    let target = match r.action {
        Action::Render => r
            .format
            .as_deref()
            .filter(|f| caps.render_formats.contains(f))
            .ok_or_else(|| invalid("Choose a supported image format."))?,
        Action::Text => "txt",
        _ => "pdf",
    };
    let dpi = r.dpi.unwrap_or(144);
    if r.action == Action::Render && !(1..=600).contains(&dpi) {
        return Err(invalid("Choose 1 to 600 DPI."));
    }
    let mut bytes = 0u64;
    for path in &r.inputs {
        let size = source_size(path)?;
        bytes = bytes.saturating_add(size);
        if r.action != Action::Images {
            check_pdf_size(size)?;
        }
    }
    if bytes > LARGE_INPUT_BYTES && !r.confirm_large {
        return Err(AppError::ConsentRequired { bytes });
    }
    let request = ConversionRequest {
        family: if r.action == Action::Images {
            AssetFamily::Image
        } else {
            AssetFamily::Document
        },
        input_path: input.to_string_lossy().into_owned(),
        output_path: String::new(),
        output_root: root.to_owned(),
        output_format: OutputFormat(target.to_owned()),
        options: serde_json::json!({"pdf_action":r.action,"source_count":n,"confirm_large":r.confirm_large}),
    };
    admit()?;
    if r.action == Action::Images {
        return Ok(manager.submit_assembly(request, r.inputs, image::images_to_pdf));
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use super::{reader, tools};
        match r.action {
            Action::Render => Ok(manager.submit_folder(request, move |job| {
                reader::producer(
                    Path::new(&job.input_path),
                    &pages,
                    dpi,
                    &job.output_format.0,
                )
            })),
            Action::Text => Ok(
                manager.submit_assembly(request, r.inputs, move |files, ctx| {
                    reader::text(&files[0], &pages, &|| ctx.is_cancelled())
                }),
            ),
            Action::Extract | Action::Merge | Action::Compact => Ok(manager.submit_assembly(
                request,
                r.inputs,
                move |files, ctx| tools::assemble(files, &pages, r.action == Action::Compact, ctx),
            )),
            _ => Err(invalid("Invalid document action.")),
        }
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    Err(invalid("PDF reader unavailable."))
}

#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranges_are_ordered_positive_and_bounded() {
        assert_eq!(page_numbers(" 1, 3-5, 9 ").unwrap(), vec![1, 3, 4, 5, 9]);
        assert!(page_numbers(" ").unwrap().is_empty());
        for bad in [
            "0",
            "4-1",
            "1,1",
            "2-5,5",
            "7,3",
            "1-999999999",
            "1,,2",
            "-1",
            "3-",
            "1-2-3",
            "1,",
            "10001",
        ] {
            assert!(page_numbers(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn picker_is_derived_from_writable_pdf_routes() {
        let extensions = capabilities().image_extensions;
        assert!(
            extensions.contains(&"jpg")
                && extensions.contains(&"jpeg")
                && extensions.contains(&"png")
        );
        assert!(!extensions.contains(&"svg") && !extensions.contains(&"pdf"));
    }
    #[test]
    fn inspect_rejects_impostors() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.pdf");
        std::fs::write(&fake, b"not a document").unwrap();
        assert!(inspect(&[fake], true).is_err());
        assert!(inspect(&[], false).is_err());
    }
}
