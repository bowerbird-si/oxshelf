//! Image storage, authorization and raster processing.

mod images;
pub(crate) use images::owns;
mod local;
mod raster;
mod s3;
pub(crate) mod storage;

pub use images::{GalleryFilter, ImageRecord, ImageService, PageImageKind, PreparedCover, ServedImage};
pub use storage::{MediaStorage, ObjectMeta, ObjectReader, StoredObject};

/// Maximum input bytes for an uploaded gallery raster or cover (excluding draw.io).
///
/// For example, reject a spooled cover with a length greater than this limit before reading it.
pub const RASTER_UPLOAD_LIMIT: u64 = raster::MAX_BYTES;
