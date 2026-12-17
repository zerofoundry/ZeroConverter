//! Page import keeps text and vector content. Document-level bookmarks, forms,
//! attachments and links between pages may be lost or broken. A full rewrite
//! can invalidate signatures and discards incremental revision history.

use super::reader::{
    self,
    native::{Api, FileWrite, Handle},
};
use crate::{app_error::AppError, conversion::traits::ExecContext};
use std::{ffi::c_void, path::PathBuf, ptr};

// Bound the combined job as well as each file checked by the reader.
const MAX_BYTES: usize = 256 * 1024 * 1024;
const MAX_PAGES: usize = 10_000;
const FPDF_NO_INCREMENTAL: u32 = 1 << 1;

/// Assemble one in-memory PDF on a blocking worker. Inputs keep their order.
/// A single input accepts strictly increasing one-based pages (empty means
/// all). Compaction rewrites one whole document and must reduce its size.
/// The caller owns staging, input guards and publication.
pub fn assemble(
    inputs: &[PathBuf],
    pages: &[u32],
    compact: bool,
    ctx: &ExecContext,
) -> Result<Vec<u8>, AppError> {
    ctx.check_cancelled()?;
    let Some(first) = inputs.first() else {
        return Err(AppError::Validate("Choose at least one PDF.".into()));
    };
    if compact && (inputs.len() != 1 || !pages.is_empty()) {
        return Err(AppError::Validate(
            "To compact a PDF, choose one whole document.".into(),
        ));
    }
    if inputs.len() != 1 && !pages.is_empty() {
        return Err(AppError::Validate(
            "Choose one PDF to extract specific pages.".into(),
        ));
    }
    if inputs.len() > MAX_PAGES {
        return Err(page_limit());
    }

    ctx.report(1.0, "Opening PDF");
    ctx.check_cancelled()?;
    let api = Api::load()?;
    ctx.check_cancelled()?;
    if compact {
        let bytes = reader::read_input(first)?;
        ctx.check_cancelled()?;
        let source = Document::open(&api, &bytes)?;
        reader::selection(pages, source.count())?;
        return source.save(ctx, Some(bytes.len()));
    }

    let mut output = Document::new(&api)?;
    let mut remaining = MAX_BYTES;
    let mut count = 0;
    for (index, input) in inputs.iter().enumerate() {
        ctx.check_cancelled()?;
        let bytes = reader::read_input(input)?;
        ctx.check_cancelled()?;
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| AppError::Validate("Choose PDFs totaling at most 256 MiB.".into()))?;
        let source = Document::open(&api, &bytes)?;
        let selected = reader::selection(pages, source.count())?;
        if selected.len() > MAX_PAGES - count {
            return Err(page_limit());
        }
        ctx.check_cancelled()?;
        output.append(&source, &selected, count)?;
        count += selected.len();
        ctx.report(
            1.0 + 84.0 * (index + 1) as f32 / inputs.len() as f32,
            "Importing PDF pages",
        );
    }
    output.save(ctx, None)
}

fn page_limit() -> AppError {
    AppError::Validate(format!("Choose at most {MAX_PAGES} pages in total."))
}

struct Document<'a> {
    api: &'a Api,
    raw: Handle,
    _backing: &'a [u8],
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        // SAFETY: each non-null handle has one owner. Both the library and
        // any borrowed source bytes remain live through CloseDocument.
        unsafe { (self.api.FPDF_CloseDocument)(self.raw) }
    }
}

impl<'a> Document<'a> {
    fn new(api: &'a Api) -> Result<Self, AppError> {
        // SAFETY: the API guard holds an initialized, exclusive session.
        let raw = unsafe { (api.FPDF_CreateNewDocument)() };
        if raw.is_null() {
            return Err(AppError::Execute("Could not create a new PDF.".into()));
        }
        Ok(Self {
            api,
            raw,
            _backing: &[],
        })
    }

    fn open(api: &'a Api, bytes: &'a [u8]) -> Result<Self, AppError> {
        // SAFETY: the handle borrows this immutable slice until drop.
        let raw = unsafe { (api.FPDF_LoadMemDocument64)(bytes.as_ptr(), bytes.len(), ptr::null()) };
        if raw.is_null() {
            // SAFETY: same session and thread as the failed load.
            return Err(match unsafe { (api.FPDF_GetLastError)() } {
                4 => AppError::Validate(
                    "This PDF requires a password. Choose an unlocked PDF.".into(),
                ),
                _ => {
                    AppError::Probe("Could not open the PDF. Choose a complete, valid PDF.".into())
                }
            });
        }
        Ok(Self {
            api,
            raw,
            _backing: bytes,
        })
    }

    fn count(&self) -> u32 {
        // SAFETY: self owns a live document.
        unsafe { (self.api.FPDF_GetPageCount)(self.raw) }.max(0) as u32
    }

    fn append(
        &mut self,
        source: &Document<'_>,
        pages: &[u32],
        offset: usize,
    ) -> Result<(), AppError> {
        // Import each source in one call so pages can share fonts and images.
        let indices: Vec<i32> = pages.iter().map(|&n| n as i32 - 1).collect();
        // SAFETY: distinct live documents, validated indices and insertion
        // point. PDFium copies the selected pages during this call.
        let ok = unsafe {
            (self.api.FPDF_ImportPagesByIndex)(
                self.raw,
                source.raw,
                indices.as_ptr(),
                indices.len() as u32,
                offset as i32,
            )
        };
        if ok == 0 || self.count() as usize != offset + indices.len() {
            return Err(AppError::Execute(
                "Could not copy all selected PDF pages.".into(),
            ));
        }
        Ok(())
    }

    fn save(&self, ctx: &ExecContext, compact_size: Option<usize>) -> Result<Vec<u8>, AppError> {
        ctx.check_cancelled()?;
        ctx.report(90.0, "Writing PDF");
        ctx.check_cancelled()?;
        let limit = compact_size.map_or(MAX_BYTES, |size| size.saturating_sub(1).min(MAX_BYTES));
        let mut writer = Writer::new(ctx, limit);
        // SAFETY: the synchronous callback receives the pointer to this
        // whole writer via its first field. It cannot outlive the call.
        let ok = unsafe {
            (self.api.FPDF_SaveAsCopy)(
                self.raw,
                ptr::from_mut(&mut writer).cast(),
                FPDF_NO_INCREMENTAL,
            )
        };
        ctx.check_cancelled()?;
        match writer.failure {
            Some(Failure::Limit) if compact_size.is_some() => Err(AppError::Validate(
                "Lossless compaction did not make this PDF smaller. Keep the original.".into(),
            )),
            Some(Failure::Limit) => Err(AppError::Validate(
                "The output PDF exceeds 256 MiB. Choose fewer pages.".into(),
            )),
            Some(Failure::Allocation) => Err(AppError::Execute(
                "Not enough memory to write the PDF. Choose fewer pages.".into(),
            )),
            None if ok != 0
                && writer.bytes.starts_with(b"%PDF-")
                && writer.bytes.trim_ascii_end().ends_with(b"%%EOF") =>
            {
                Ok(writer.bytes)
            }
            _ => Err(AppError::Execute(
                "Could not finish writing the PDF.".into(),
            )),
        }
    }
}

enum Failure {
    Limit,
    Allocation,
    InvalidBlock,
}

#[repr(C)]
struct Writer<'a> {
    base: FileWrite,
    ctx: &'a ExecContext,
    bytes: Vec<u8>,
    limit: usize,
    failure: Option<Failure>,
}

impl<'a> Writer<'a> {
    fn new(ctx: &'a ExecContext, limit: usize) -> Self {
        Self {
            base: FileWrite {
                version: 1,
                write_block,
            },
            ctx,
            bytes: Vec::new(),
            limit,
            failure: None,
        }
    }
}

unsafe extern "C" fn write_block(base: *mut FileWrite, data: *const c_void, size: u32) -> i32 {
    // SAFETY: base is the first field of our repr(C) Writer. SaveAsCopy
    // gives the callback exclusive access for the duration of each write.
    let writer = unsafe { &mut *base.cast::<Writer<'_>>() };
    if writer.failure.is_some() || writer.ctx.is_cancelled() {
        return 0;
    }
    let len = size as usize;
    if len == 0 {
        return 1;
    }
    // Keep failures sticky even if PDFium continues calling WriteBlock.
    if len > writer.limit - writer.bytes.len() {
        writer.failure = Some(Failure::Limit);
    } else if data.is_null() {
        writer.failure = Some(Failure::InvalidBlock);
    } else if writer.bytes.try_reserve(len).is_err() {
        writer.failure = Some(Failure::Allocation);
    } else {
        // SAFETY: PDFium provides len readable bytes until we return.
        writer
            .bytes
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast(), len) });
        return 1;
    }
    0
}

#[cfg(test)]
mod tests;
