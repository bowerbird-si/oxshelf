//! Image storage, authorization and raster processing.

mod images;
pub(crate) use images::owns;
mod local;
mod raster;
mod s3;
pub(crate) mod storage;

pub use images::{GalleryFilter, ImageRecord, ImageService, PageImageKind, PreparedCover, ServedImage};
pub use storage::{MediaStorage, ObjectMeta, ObjectReader, StoredObject};
