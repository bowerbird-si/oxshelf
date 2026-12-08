use std::sync::Arc;

use laravel_rust_image::{Alignment, Format, ImageManager, ImageOptions};
use tokio::sync::Semaphore;

use crate::{DomainError, DomainResult};

pub(super) const MAX_BYTES: u64 = 50 * 1024 * 1024;
const INVALID: DomainError = DomainError::Invalid("invalid or unsupported raster image");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Raster {
    Png,
    Jpeg,
    Gif,
    Webp,
    Avif,
}

impl Raster {
    pub(super) fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            Some(Self::Webp)
        } else if bytes.get(4..8) == Some(b"ftyp") && matches!(bytes.get(8..12), Some(b"avif" | b"avis")) {
            Some(Self::Avif)
        } else {
            None
        }
    }

    pub(super) fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
        }
    }

    pub(super) fn permits(self, ext: &str) -> bool {
        matches!(
            (self, ext),
            (Self::Png, "png")
                | (Self::Jpeg, "jpg" | "jpeg")
                | (Self::Gif, "gif")
                | (Self::Webp, "webp")
                | (Self::Avif, "avif")
        )
    }

    fn format(self) -> DomainResult<Format> {
        Ok(match self {
            Self::Png => Format::Png,
            Self::Jpeg => Format::Jpeg,
            Self::Gif => Format::Gif,
            Self::Webp => Format::Webp,
            Self::Avif => return Err(INVALID),
        })
    }
}

/// Parsing the container terminator matters. Raster decoders may accept
/// trailing bytes, which would let an uploaded image carry another file.
fn png(bytes: &[u8]) -> Option<bool> {
    let mut remaining = bytes.get(8..)?;
    let mut animated = false;
    while !remaining.is_empty() {
        let size = u32::from_be_bytes(remaining.get(..4)?.try_into().ok()?) as usize;
        let kind = remaining.get(4..8)?;
        remaining = remaining.get(size.checked_add(12)?..)?;
        if kind == b"acTL" {
            animated = true;
        }
        if kind == b"IEND" {
            return (size == 0 && remaining.is_empty()).then_some(animated);
        }
    }
    None
}

fn gif(bytes: &[u8]) -> Option<()> {
    fn table_size(packed: u8) -> usize {
        if packed & 128 != 0 {
            3 << ((packed & 7) + 1)
        } else {
            0
        }
    }
    let mut rest = bytes.get(13 + table_size(*bytes.get(10)?)..)?;
    loop {
        rest = match *rest.first()? {
            0x3b => return (rest.len() == 1).then_some(()),
            0x21 => rest.get(2..)?,
            0x2c => rest.get(11 + table_size(*rest.get(9)?)..)?,
            _ => return None,
        };
        loop {
            let n = usize::from(*rest.first()?);
            rest = rest.get(n + 1..)?;
            if n == 0 {
                break;
            }
        }
    }
}

fn jpeg(bytes: &[u8]) -> Option<()> {
    let mut rest = bytes.get(2..)?;
    let mut entropy = false;
    loop {
        if entropy {
            rest = rest.get(rest.iter().position(|b| *b == 0xff)?..)?;
        } else if rest.first() != Some(&0xff) {
            return None;
        }
        let marker = rest.iter().position(|b| *b != 0xff)?;
        let code = rest[marker];
        rest = rest.get(marker + 1..)?;
        match code {
            0xd9 => return rest.is_empty().then_some(()),
            0x00 | 0xd0..=0xd7 if entropy => continue,
            0x00 | 0xd0..=0xd8 => return None,
            _ => {}
        }
        let n = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
        if n < 2 {
            return None;
        }
        rest = rest.get(n..)?;
        entropy = code == 0xda;
    }
}

pub(super) struct Processed {
    pub original: Vec<u8>,
    pub thumbnail: Vec<u8>,
    pub scaled: Option<Vec<u8>>,
    pub kind: Raster,
}

pub(super) async fn process(bytes: Vec<u8>, ext: &str, max_bytes: u64) -> DomainResult<Processed> {
    process_image(bytes, ext, max_bytes, false).await
}

pub(super) async fn process_cover(bytes: Vec<u8>, ext: &str) -> DomainResult<Processed> {
    process_image(bytes, ext, MAX_BYTES, true).await
}

pub(super) async fn process_system(
    bytes: Vec<u8>,
    ext: &str,
    width: Option<u32>,
    height: Option<u32>,
    force_png: bool,
) -> DomainResult<(Vec<u8>, Raster)> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(INVALID);
    }
    let kind = Raster::sniff(&bytes)
        .filter(|kind| kind.permits(ext))
        .ok_or(INVALID)?;
    static WORKERS: std::sync::LazyLock<Arc<Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(Semaphore::new(2)));
    let permit = WORKERS
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| DomainError::Storage)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match kind {
            Raster::Png => {
                png(&bytes).ok_or(INVALID)?;
            }
            Raster::Jpeg => {
                jpeg(&bytes).ok_or(INVALID)?;
            }
            Raster::Gif => {
                gif(&bytes).ok_or(INVALID)?;
            }
            Raster::Webp => {
                let size = bytes
                    .get(4..8)
                    .and_then(|b| b.try_into().ok())
                    .map(u32::from_le_bytes);
                if size.map(u64::from).map(|size| size + 8) != Some(bytes.len() as u64) {
                    return Err(INVALID);
                }
            }
            Raster::Avif => return Err(INVALID),
        }
        let out_kind = if force_png { Raster::Png } else { kind };
        let format = out_kind.format()?;
        let mut options = ImageOptions::default();
        options.max_dimension = 8192;
        options.max_pixels = 20_000_000;
        options.max_input_bytes = usize::try_from(MAX_BYTES).unwrap_or(usize::MAX);
        options.decode_animation = false;
        options.strip = true;
        let mut image = ImageManager::new(options).read(&bytes).map_err(|_| INVALID)?;
        match (width, height) {
            (Some(w), Some(h)) if w == h => {
                image.cover(w, h, Alignment::Center).map_err(|_| INVALID)?;
            }
            (w, h) if w.is_some() || h.is_some() => {
                image.scale_down(w, h).map_err(|_| INVALID)?;
            }
            _ => {}
        }
        let encoded = image.encode(format, None).map_err(|_| INVALID)?.into_bytes();
        Ok((encoded, out_kind))
    })
    .await
    .map_err(|_| DomainError::Storage)?
}

async fn process_image(bytes: Vec<u8>, ext: &str, max_bytes: u64, cover: bool) -> DomainResult<Processed> {
    if bytes.len() as u64 > max_bytes {
        return Err(INVALID);
    }
    let kind = Raster::sniff(&bytes)
        .filter(|kind| kind.permits(ext))
        .ok_or(INVALID)?;
    // Bound decoded memory across requests, not just individual raster dimensions.
    static WORKERS: std::sync::LazyLock<Arc<Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(Semaphore::new(2)));
    let permit = WORKERS
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| DomainError::Storage)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let animated = match kind {
            Raster::Png => png(&bytes).ok_or(INVALID)?,
            Raster::Jpeg => {
                jpeg(&bytes).ok_or(INVALID)?;
                false
            }
            Raster::Gif => {
                gif(&bytes).ok_or(INVALID)?;
                true
            }
            Raster::Webp => {
                let size = bytes
                    .get(4..8)
                    .and_then(|b| b.try_into().ok())
                    .map(u32::from_le_bytes);
                if size.map(u64::from).map(|size| size + 8) != Some(bytes.len() as u64) {
                    return Err(INVALID);
                }
                // Animated WebP is decoded as a still by the published package.
                bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|flag| flag & 2 != 0)
            }
            Raster::Avif => return Err(INVALID),
        };
        let format = kind.format()?;
        let mut options = ImageOptions::default();
        options.max_dimension = 8192;
        options.max_pixels = 20_000_000;
        options.max_input_bytes = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        options.decode_animation = false;
        options.strip = true;
        let mut image = ImageManager::new(options).read(&bytes).map_err(|_| INVALID)?;
        if cover {
            image.scale_down(Some(512), Some(512)).map_err(|_| INVALID)?;
        }
        let mut thumb = image.clone();
        let thumbnail = thumb
            .cover(150, 150, Alignment::Center)
            .and_then(|thumb| thumb.encode(format, None))
            .map_err(|_| INVALID)?
            .into_bytes();
        let scaled = if animated || cover {
            None
        } else {
            let mut scaled = image
                .scale_down(Some(1680), None)
                .and_then(|image| image.encode(format, None))
                .map_err(|_| INVALID)?
                .into_bytes();
            if scaled.len() > bytes.len() {
                scaled.clone_from(&bytes);
            }
            Some(scaled)
        };
        Ok(Processed {
            original: if cover {
                image.encode(format, None).map_err(|_| INVALID)?.into_bytes()
            } else {
                bytes
            },
            thumbnail,
            scaled,
            kind,
        })
    })
    .await
    .map_err(|_| DomainError::Storage)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_disguised_or_appended_content() -> Result<(), laravel_rust_image::Error> {
        let png = ImageManager::default().create(12, 12)?.to_png()?.into_bytes();
        assert!(process(png.clone(), "png", MAX_BYTES).await.is_ok());
        let mut trailing = png;
        trailing.extend_from_slice(b"<script>alert(1)</script>");
        assert!(process(trailing, "png", MAX_BYTES).await.is_err());
        assert!(
            process(
                b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(),
                "png",
                MAX_BYTES
            )
            .await
            .is_err()
        );
        assert!(
            process(b"<!doctype html><title>a</title>".to_vec(), "png", MAX_BYTES)
                .await
                .is_err()
        );
        Ok(())
    }
}
