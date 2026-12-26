//! Read-only Windows x64 PDF support. Call these operations on a blocking worker.
//! A producer owns one exclusive PDFium session until dropped.
mod document;
pub(super) mod native;

use crate::app_error::AppError;
use crate::conversion::folder::PageProducer;
use document::Document;
use image::{
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    ExtendedColorType, ImageEncoder,
};
use std::{fs::File, io::Read, path::Path};

pub(super) const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PAGES: u32 = 10_000;
const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;

pub fn available() -> bool {
    native::available()
}

pub(super) fn read_input(input: &Path) -> Result<Vec<u8>, AppError> {
    let io = |e: std::io::Error| AppError::Io(format!("Could not read the PDF: {e}"));
    let mut file = File::open(input).map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() || metadata.len() > MAX_INPUT_BYTES {
        return Err(AppError::Validate(
            "Choose a PDF file up to 256 MiB.".into(),
        ));
    }
    let mut data = Vec::new();
    data.try_reserve_exact(metadata.len() as usize)
        .map_err(|_| allocation())?;
    data.resize(metadata.len() as usize, 0);
    file.read_exact(&mut data).map_err(io)?;
    if file.read(&mut [0]).map_err(io)? != 0 {
        return Err(AppError::Io(
            "The PDF changed while it was being read. Try again.".into(),
        ));
    }
    if !data.starts_with(b"%PDF-") || !has_end_marker(&data) {
        return Err(AppError::Probe(
            "Invalid or incomplete PDF. Choose a complete PDF file.".into(),
        ));
    }
    Ok(data)
}

/// Downloads, mail gateways and disk tools often leave bytes behind the end
/// marker: any amount of blank padding, or a short note. Readers look for the
/// marker in the last kilobyte, so do the same once the padding is gone. A
/// file that was cut off has no marker there and is still refused.
fn has_end_marker(data: &[u8]) -> bool {
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == 0;
    let end = data.iter().rposition(|b| !blank(b)).map_or(0, |i| i + 1);
    data[end.saturating_sub(1024)..end]
        .windows(5)
        .any(|w| w == b"%%EOF")
}

fn allocation() -> AppError {
    AppError::Execute("Not enough memory. Try a smaller PDF or lower resolution.".into())
}

fn range_error() -> AppError {
    AppError::Validate("Choose unique page numbers in ascending order within the document.".into())
}

/// One-based source numbers, ordered. Empty input means the entire document.
pub(super) fn selection(pages: &[u32], total: u32) -> Result<Vec<u32>, AppError> {
    if total == 0 || total > MAX_PAGES {
        return Err(AppError::Validate(format!(
            "Choose a PDF with 1 to {MAX_PAGES} pages."
        )));
    }
    if pages.len() > total as usize
        || pages.first() == Some(&0)
        || pages.last().is_some_and(|&p| p > total)
        || pages.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(range_error());
    }
    if pages.is_empty() {
        Ok((1..=total).collect())
    } else {
        Ok(pages.to_vec())
    }
}

/// `None` while another PDF job has the engine: it can hold it for minutes,
/// and the count is only shown.
pub fn page_count_if_free(input: &Path) -> Result<Option<u32>, AppError> {
    if native::busy() {
        return Ok(None);
    }
    page_count(input).map(Some)
}

pub fn page_count(input: &Path) -> Result<u32, AppError> {
    Ok(Document::open(input, &[])?.pages.len() as u32)
}

enum Format {
    Png,
    Jpeg,
    WebP,
}
struct Producer {
    doc: Document,
    dpi: u32,
    format: Format,
}

pub fn producer(
    input: &Path,
    pages: &[u32],
    dpi: u32,
    format: &str,
) -> Result<Box<dyn PageProducer>, AppError> {
    let format = match format {
        "png" => Format::Png,
        "jpg" | "jpeg" => Format::Jpeg,
        "webp" => Format::WebP,
        _ => {
            return Err(AppError::Validate(
                "Choose PNG, JPG or WebP for PDF pages.".into(),
            ))
        }
    };
    if !(1..=600).contains(&dpi) {
        return Err(AppError::Validate(
            "Choose a resolution between 1 and 600 dpi.".into(),
        ));
    }
    Ok(Box::new(Producer {
        doc: Document::open(input, pages)?,
        dpi,
        format,
    }))
}

impl PageProducer for Producer {
    fn page_count(&self) -> u32 {
        self.doc.pages.len() as u32
    }
    fn page_number(&self, index: u32) -> u32 {
        index
            .checked_sub(1)
            .and_then(|n| self.doc.pages.get(n as usize).copied())
            .unwrap_or_default()
    }
    fn render(&mut self, index: u32) -> Result<Vec<u8>, AppError> {
        let (rgb, w, h) = self.doc.page(index)?.draw(self.dpi)?;
        let mut out = Vec::new();
        let color = ExtendedColorType::Rgb8;
        match self.format {
            Format::Png => PngEncoder::new(&mut out).write_image(&rgb, w, h, color),
            Format::Jpeg => {
                JpegEncoder::new_with_quality(&mut out, 90).write_image(&rgb, w, h, color)
            }
            Format::WebP => WebPEncoder::new_lossless(&mut out).write_image(&rgb, w, h, color),
        }
        .map_err(|e| {
            AppError::Execute(format!(
                "Could not encode PDF page {}: {e}",
                self.page_number(index)
            ))
        })?;
        Ok(out)
    }
}

/// UTF-8, normalized line breaks, one form feed between consecutive selected pages.
pub fn text(
    input: &Path,
    pages: &[u32],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, AppError> {
    if cancelled() {
        return Err(AppError::Cancelled);
    }
    let doc = Document::open(input, pages)?;
    let mut output = String::new();
    for index in 1..=doc.pages.len() as u32 {
        if cancelled() {
            return Err(AppError::Cancelled);
        }
        let page = doc.page(index)?.text()?;
        if output.len() + page.len() + 3 > MAX_TEXT_BYTES {
            return Err(AppError::Validate(
                "Extracted text exceeds 32 MiB. Choose fewer pages.".into(),
            ));
        }
        if index > 1 {
            output.push_str("\n\x0c\n");
        }
        output.push_str(&page);
    }
    if cancelled() {
        return Err(AppError::Cancelled);
    }
    if output.trim().is_empty() {
        return Err(AppError::Execute(
            "No text layer was found on the selected pages. Scanned pages require OCR.".into(),
        ));
    }
    Ok(output.into_bytes())
}

#[cfg(test)]
mod tests;
