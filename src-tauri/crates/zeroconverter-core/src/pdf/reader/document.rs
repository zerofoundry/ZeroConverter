//! Safe owners for PDFium handles. A page borrows its document, which holds
//! the source allocation, initialized library and serialization guard.
use super::{
    allocation,
    native::{Api, Handle, Pause},
    range_error, read_input, selection, AppError,
};
use crate::image_limits::{check_pixel_budget, dimensions_from_pair};
use std::{path::Path, ptr};

pub(super) struct Document {
    api: Api,
    raw: Handle,
    _data: Vec<u8>,
    pub(super) pages: Vec<u32>,
}

impl Drop for Document {
    fn drop(&mut self) {
        // SAFETY: all pages closed before this document; its bytes remain alive.
        unsafe { (self.api.FPDF_CloseDocument)(self.raw) }
    }
}

impl Document {
    pub(super) fn open(input: &Path, pages: &[u32]) -> Result<Self, AppError> {
        let api = Api::load()?;
        let data = read_input(input)?;
        // SAFETY: the source allocation lives until CloseDocument and is never resized.
        let raw = unsafe { (api.FPDF_LoadMemDocument64)(data.as_ptr(), data.len(), ptr::null()) };
        if raw.is_null() {
            // SAFETY: the most recent call on the current thread failed.
            return Err(if unsafe { (api.FPDF_GetLastError)() } == 4 {
                AppError::Validate("This PDF requires a password. Choose an unlocked copy.".into())
            } else {
                AppError::Probe("The PDF could not be opened. Check the file and try again.".into())
            });
        }
        let mut doc = Self {
            api,
            raw,
            _data: data,
            pages: Vec::new(),
        };
        // SAFETY: raw is a verified live document handle.
        let total = unsafe { (doc.api.FPDF_GetPageCount)(raw) };
        doc.pages = selection(pages, total.max(0) as u32)?;
        Ok(doc)
    }

    pub(super) fn page(&self, index: u32) -> Result<Page<'_>, AppError> {
        let number = *self
            .pages
            .get(index.checked_sub(1).ok_or_else(range_error)? as usize)
            .ok_or_else(range_error)?;
        // SAFETY: all source numbers are valid and one-based.
        let raw = unsafe { (self.api.FPDF_LoadPage)(self.raw, number as i32 - 1) };
        if raw.is_null() {
            return Err(AppError::Execute(format!(
                "Could not open PDF page {number}."
            )));
        }
        Ok(Page {
            api: &self.api,
            raw,
            number,
        })
    }
}

pub(super) struct Page<'a> {
    api: &'a Api,
    raw: Handle,
    number: u32,
}
impl Drop for Page<'_> {
    fn drop(&mut self) {
        // SAFETY: the page is closed exactly once while its document is borrowed.
        unsafe { (self.api.FPDF_ClosePage)(self.raw) }
    }
}

extern "C" fn no_pause(_: *mut Pause) -> i32 {
    0
}

fn dimensions(w: f32, h: f32, dpi: u32) -> Result<(u32, u32), AppError> {
    let px = |pt: f32| {
        let n = (f64::from(pt) * f64::from(dpi) / 72.).round();
        if !(1.0..=32768.0).contains(&n) {
            return Err(AppError::Validate(
                "Invalid PDF page size. Choose a resolution producing 1 to 32768 pixels per side."
                    .into(),
            ));
        }
        Ok(n as u32)
    };
    let (w, h) = (px(w)?, px(h)?);
    check_pixel_budget(&dimensions_from_pair(w, h))?;
    Ok((w, h))
}

impl Page<'_> {
    fn failed(&self) -> AppError {
        AppError::Execute(format!("Could not read PDF page {}.", self.number))
    }

    pub(super) fn draw(&self, dpi: u32) -> Result<(Vec<u8>, u32, u32), AppError> {
        let api = self.api;
        // SAFETY: this method borrows a live page of the exclusive session.
        let (w, h) = unsafe {
            dimensions(
                (api.FPDF_GetPageWidthF)(self.raw),
                (api.FPDF_GetPageHeightF)(self.raw),
                dpi,
            )?
        };
        let pixels = w as usize * h as usize;
        let mut rgb = Vec::<u8>::new();
        rgb.try_reserve_exact(pixels * 4)
            .map_err(|_| allocation())?;
        rgb.resize(pixels * 4, 255);
        let (x, y) = (w as i32, h as i32);
        let mut pause = Pause {
            version: 1,
            check: no_pause,
            user: ptr::null_mut(),
        };
        // SAFETY: checked dimensions, x*4 pitch, y rows of white BGRx. No Rust
        // access to the allocation until rendering and native bitmap cleanup end.
        unsafe {
            let bmp = (api.FPDFBitmap_CreateEx)(x, y, 3, rgb.as_mut_ptr(), x * 4);
            if bmp.is_null() {
                return Err(allocation());
            }
            let status =
                (api.FPDF_RenderPageBitmap_Start)(bmp, self.raw, 0, 0, x, y, 0, 1, &mut pause);
            (api.FPDF_RenderPage_Close)(self.raw);
            (api.FPDFBitmap_Destroy)(bmp);
            if status != 2 {
                return Err(self.failed());
            }
        }
        // Read one complete BGRx pixel before overwriting any of it.
        for i in 0..pixels {
            let pixel = [rgb[4 * i + 2], rgb[4 * i + 1], rgb[4 * i]];
            rgb[3 * i..3 * i + 3].copy_from_slice(&pixel);
        }
        rgb.truncate(pixels * 3);
        Ok((rgb, w, h))
    }

    pub(super) fn text(&self) -> Result<String, AppError> {
        // SAFETY: text handle is a temporary child of the live page.
        let layer = unsafe { (self.api.FPDFText_LoadPage)(self.raw) };
        if layer.is_null() {
            return Err(self.failed());
        }
        let result = self.read_layer(layer);
        // SAFETY: no retained references to the text layer.
        unsafe { (self.api.FPDFText_ClosePage)(layer) };
        result
    }

    fn read_layer(&self, layer: Handle) -> Result<String, AppError> {
        // SAFETY: the caller keeps the text handle alive until this returns.
        let count = unsafe { (self.api.FPDFText_CountChars)(layer) };
        if count < 0 {
            return Err(self.failed());
        }
        if count == 0 {
            return Ok(String::new());
        }
        if count > 1_000_000 {
            return Err(AppError::Validate(format!(
                "Page {} contains too much text to extract.",
                self.number
            )));
        }
        // Reserve for surrogate pairs plus the terminating zero.
        let mut units = vec![0u16; count as usize * 2 + 1];
        // SAFETY: the output can hold two code units per requested character plus NUL.
        let written = unsafe { (self.api.FPDFText_GetText)(layer, 0, count, units.as_mut_ptr()) };
        if written <= 0 || written as usize > units.len() {
            return Err(self.failed());
        }
        units.truncate(written as usize - 1);
        // A broken font map can yield half a surrogate pair. Keep the rest.
        let text = String::from_utf16_lossy(&units);
        Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

#[cfg(test)]
#[test]
fn page_dimensions_are_checked_before_allocation() {
    assert_eq!(dimensions(360., 540., 144).unwrap(), (720, 1080));
    assert!(dimensions(5100., 5100., 144).is_err());
    assert!(dimensions(f32::NAN, 540., 144).is_err());
    assert!(dimensions(1., f32::INFINITY, 144).is_err());
}
