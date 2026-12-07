//! BookStack document exports and shared portable ZIP wire types.

mod formatter;
mod models;
mod pdf;
mod references;
mod svg;
mod zip_export;

pub use formatter::{ExportDocument, ExportFormat, ExportFormatter};
pub use models::*;
pub use pdf::{PdfExportError, PdfGenerator};
pub use references::*;
pub use zip_export::ExportArchive;

/// Whether a string is truthy under PHP's string-to-bool conversion.
///
/// ```
/// use oxshelf_core::exports::php_truthy;
/// assert!(!php_truthy("0"));
/// assert!(php_truthy(" 0"));
/// ```
pub fn php_truthy(s: &str) -> bool {
    !s.is_empty() && s != "0"
}
