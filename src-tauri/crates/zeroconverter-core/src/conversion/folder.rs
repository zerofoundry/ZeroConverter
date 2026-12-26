//! Ordered outputs are staged together. The producer supplies bytes, never file names.
use super::traits::ExecContext;
use super::types::ConversionRequest;
use crate::app_error::AppError;
use std::path::Path;
use zero_fs::Clobber;

/// A validated selection, in the order chosen by the caller. Render positions
/// start at one. The producer stays on the worker where it was opened.
pub trait PageProducer {
    fn page_count(&self) -> u32;
    /// Original page number for the output name. A subset must be strictly
    /// increasing. Both methods receive the one-based selection position.
    fn page_number(&self, index: u32) -> u32 {
        index
    }
    fn render(&mut self, index: u32) -> Result<Vec<u8>, AppError>;
}

pub(crate) type OpenPages =
    Box<dyn FnOnce(&ConversionRequest) -> Result<Box<dyn PageProducer>, AppError> + Send>;

pub(super) struct Selection {
    producer: Box<dyn PageProducer>,
    numbers: Vec<u32>,
    width: usize,
}

impl Selection {
    pub(super) fn validate(
        request: &ConversionRequest,
        ctx: &ExecContext,
        open: OpenPages,
    ) -> Result<Self, AppError> {
        let extension = &request.output_format.0;
        if extension.is_empty() || !extension.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(AppError::Validate("Invalid page file extension.".into()));
        }
        let producer = open(request)?;
        let count = producer.page_count();
        if count == 0 {
            return Err(AppError::Validate("Select at least one page.".into()));
        }
        let mut numbers = Vec::new();
        let mut previous = 0;
        for index in 1..=count {
            ctx.check_cancelled()?;
            let number = producer.page_number(index);
            if number <= previous {
                return Err(AppError::Validate(
                    "Select unique pages in increasing order, starting at 1 or above.".into(),
                ));
            }
            numbers.push(number);
            previous = number;
        }
        Ok(Self {
            producer,
            numbers,
            width: previous.to_string().len().max(3),
        })
    }

    pub(super) fn stage(
        mut self,
        staged: &Path,
        destination: &Path,
        extension: &str,
        ctx: &ExecContext,
    ) -> Result<(u64, Vec<String>), AppError> {
        std::fs::create_dir(staged).map_err(super::grouped::io_error)?;
        let width = self.width;
        let count = self.numbers.len();
        let mut paths = Vec::new();
        let mut total = 0;
        for (index, number) in (1..=count as u32).zip(self.numbers) {
            ctx.check_cancelled()?;
            let bytes = self.producer.render(index)?;
            ctx.check_cancelled()?;
            if bytes.is_empty() {
                return Err(AppError::Execute(format!("Page {index} is empty.")));
            }
            let name = format!("{number:0width$}.{extension}");
            zero_fs::write_output(&staged.join(&name), &bytes, Clobber::Never)
                .map_err(super::grouped::io_error)?;
            total += bytes.len() as u64;
            paths.push(destination.join(name).to_string_lossy().into_owned());
            ctx.report(
                index as f32 / count as f32 * 100.0,
                &format!("Page {index} of {count}"),
            );
        }
        Ok((total, paths))
    }
}

#[cfg(test)]
#[path = "folder_tests.rs"]
mod tests;
