//! BookStack document exports and shared portable ZIP wire types.

mod formatter;
mod import_repo;
mod models;
mod pdf;
mod references;
mod svg;
mod zip_export;
mod zip_import;
mod zip_run;

pub use formatter::{ExportDocument, ExportFormat, ExportFormatter};
pub use import_repo::{Import, ImportRepo, ImportUploadError, ImportedEntity};
pub use models::*;
pub use pdf::{PdfExportError, PdfGenerator};
pub use references::*;
pub(crate) use svg::sanitize as sanitize_svg;
pub use zip_export::ExportArchive;
pub use zip_import::{ZipExportReader, ZipValidationErrors, ZipValidationIssue};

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
