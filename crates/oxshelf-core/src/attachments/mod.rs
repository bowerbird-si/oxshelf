//! Permission-checked attachment management and HTTP download policy.

mod download;
mod service;
pub(crate) use service::safe_link as validate_import_link;

pub use download::{ByteRange, SNIFF_BYTES, SniffedMime, disposition, select_range, sniff_prefix};
pub use service::{Attachment, AttachmentDownload, AttachmentService, AttachmentUpload};
