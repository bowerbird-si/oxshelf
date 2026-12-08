use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use futures_util::TryStreamExt;
use rand::distr::{Alphanumeric, SampleString};
use reqwest::{Method, StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};
use tokio_util::io::{ReaderStream, StreamReader};

use super::{
    local,
    s3::{self, S3},
};
use crate::{
    DomainError, DomainResult,
    config::{ConfigError, OxShelfConfig, StorageMode},
};

/// Configured, confined media disks shared across requests.
///
/// ```
/// use oxshelf_core::{config::OxShelfConfig, media::MediaStorage};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("STORAGE_TYPE", "local")])?;
/// let disks = MediaStorage::new(&config, std::path::Path::new("."))?;
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
pub struct MediaStorage {
    root: PathBuf,
    pub(super) image_mutation: tokio::sync::Mutex<()>,
    image: StorageMode,
    attachment: StorageMode,
    app_base: String,
    image_base: String,
    pub(super) drawing_limit: u64,
    pub(super) stored_image_limit: u64,
    remote: Option<Arc<S3>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Disk {
    Image,
    SystemImage,
    Attachment,
    Import,
}

impl MediaStorage {
    /// Configures storage rooted at the app directory. This does not connect to S3.
    pub fn new(config: &OxShelfConfig, root: &Path) -> Result<Self, ConfigError> {
        let image = config.image_storage();
        let attachment = config.attachment_storage();
        let remote = if [image, attachment].contains(&StorageMode::S3) {
            Some(Arc::new(S3::new(config)?))
        } else {
            None
        };
        let app_base = config.url(&[])?.as_str().trim_end_matches('/').to_owned();
        let image_base = if let Some(value) = config
            .get("STORAGE_URL")
            .filter(|s| !matches!(*s, "" | "false" | "(false)"))
        {
            s3::http_url(value, "STORAGE_URL")?
                .as_str()
                .trim_end_matches('/')
                .to_owned()
        } else {
            app_base.clone()
        };
        Ok(Self {
            root: root.into(),
            image_mutation: Default::default(),
            image,
            attachment,
            app_base,
            image_base,
            drawing_limit: config.file_upload_limit_bytes(),
            stored_image_limit: config.upload_spool_limit_bytes().max(super::raster::MAX_BYTES),
            remote,
        })
    }

    pub(super) fn url(&self, disk: Disk, path: &str) -> DomainResult<String> {
        let key = key(disk, path)?;
        let base = if matches!(disk, Disk::SystemImage) && self.mode(disk) != self.image {
            &self.app_base
        } else {
            &self.image_base
        };
        Ok(format!("{base}/{}", s3::path_encode(key)))
    }

    pub(crate) fn image_url_path(&self, url: &url::Url) -> DomainResult<String> {
        if !url.username().is_empty() || url.password().is_some() {
            return Err(DomainError::NotFound);
        }
        for base in [&self.app_base, &self.image_base] {
            if let Ok(base) = url::Url::parse(base)
                && base.origin() == url.origin()
                && let Some(path) = url.path().strip_prefix(base.path().trim_end_matches('/'))
                && path.starts_with("/uploads/images/")
            {
                let path = percent_encoding::percent_decode_str(path)
                    .decode_utf8()
                    .map_err(|_| DomainError::NotFound)?;
                key(Disk::Image, &path)?;
                return Ok(path.into_owned());
            }
        }
        Err(DomainError::NotFound)
    }

    pub(super) fn mode(&self, disk: Disk) -> StorageMode {
        match disk {
            Disk::Attachment | Disk::Import => self.attachment,
            Disk::SystemImage
                if matches!(
                    self.image,
                    StorageMode::LocalSecure | StorageMode::LocalSecureRestricted
                ) =>
            {
                StorageMode::Local
            }
            _ => self.image,
        }
    }

    fn local_key(&self, disk: Disk, key: &str) -> String {
        if matches!(disk, Disk::Attachment | Disk::Import) || self.mode(disk) != StorageMode::Local {
            format!("storage/{key}")
        } else {
            format!("public/{key}")
        }
    }

    fn s3(&self) -> DomainResult<&Arc<S3>> {
        self.remote.as_ref().ok_or(DomainError::Storage)
    }

    pub(crate) async fn open(&self, disk: Disk, path: &str) -> DomainResult<StoredObject> {
        let key = key(disk, path)?;
        if self.mode(disk) != StorageMode::S3 {
            let root = self.root.clone();
            let key = self.local_key(disk, key);
            let (file, meta) = tokio::task::spawn_blocking(move || local::open(&root, &key))
                .await
                .map_err(|_| DomainError::Storage)??;
            return Ok(StoredObject {
                meta,
                source: Source::File(tokio::fs::File::from_std(file)),
            });
        }
        let s3 = self.s3()?.clone();
        let response = s3
            .send(s3.request(Method::HEAD, key, None)?, StatusCode::OK)
            .await?;
        let headers = response.headers();
        let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
        let len = value(header::CONTENT_LENGTH)
            .and_then(|v| v.parse().ok())
            .ok_or(DomainError::Storage)?;
        let etag = value(header::ETAG)
            .filter(|s| s.starts_with('"') && s.ends_with('"') && s.len() > 2)
            .ok_or(DomainError::Storage)?
            .to_owned();
        let last_modified = value(header::LAST_MODIFIED)
            .and_then(|v| httpdate::parse_http_date(v).ok())
            .and_then(http_date);
        let meta = ObjectMeta {
            len,
            etag: Some(etag),
            last_modified,
        };
        Ok(StoredObject {
            meta,
            source: Source::S3(s3, key.into()),
        })
    }

    pub(crate) async fn put<R>(
        &self,
        disk: Disk,
        path: &str,
        data: R,
        len: u64,
        mime: &'static str,
    ) -> DomainResult<()>
    where
        R: AsyncRead + AsyncSeek + Unpin + Send + Sync + 'static,
    {
        self.write(disk, path, data, len, mime, false).await.map(|_| ())
    }

    pub(crate) async fn write<R>(
        &self,
        disk: Disk,
        path: &str,
        mut data: R,
        len: u64,
        mime: &'static str,
        exclusive: bool,
    ) -> DomainResult<bool>
    where
        R: AsyncRead + AsyncSeek + Unpin + Send + Sync + 'static,
    {
        let key = key(disk, path)?;
        if self.mode(disk) != StorageMode::S3 {
            return local::put(
                &self.root,
                &self.local_key(disk, key),
                data,
                len,
                self.mode(disk) == StorageMode::Local && !matches!(disk, Disk::Attachment | Disk::Import),
                exclusive,
            )
            .await;
        }
        let mut remaining = len;
        let mut buffer = vec![0; 64 * 1024];
        let mut hash = Sha256::new();
        while remaining != 0 {
            let n = remaining.min(buffer.len() as u64) as usize;
            data.read_exact(&mut buffer[..n])
                .await
                .map_err(|_| DomainError::Storage)?;
            hash.update(&buffer[..n]);
            remaining -= n as u64;
        }
        data.rewind().await.map_err(|_| DomainError::Storage)?;
        let hash = hex::encode(hash.finalize());
        let s3 = self.s3()?;
        let mut request = s3
            .request(Method::PUT, key, Some(&hash))?
            .header(header::CONTENT_LENGTH, len)
            .header(header::CONTENT_TYPE, mime)
            .body(reqwest::Body::wrap_stream(ReaderStream::new(data.take(len))));
        if exclusive {
            request = request.header(header::IF_NONE_MATCH, "*");
        }
        let response = s3.execute(request).await?;
        match response.status() {
            StatusCode::OK => Ok(true),
            StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT if exclusive => Ok(false),
            _ => Err(DomainError::Storage),
        }
    }

    pub(super) async fn image_rendition_paths(&self, path: &str) -> DomainResult<Vec<String>> {
        let image_key = key(Disk::Image, path)?;
        let (parent, name) = image_key.rsplit_once('/').ok_or(DomainError::NotFound)?;
        let prefix = format!("{parent}/");
        if self.image == StorageMode::S3 {
            return self
                .s3()?
                .list_keys(&prefix, |candidate| {
                    key(Disk::Image, candidate).is_ok()
                        && candidate
                            .strip_prefix(&prefix)
                            .and_then(|tail| tail.split_once('/'))
                            .is_some_and(|(dir, file)| {
                                (dir.starts_with("thumbs-") || dir.starts_with("scaled-")) && file == name
                            })
                })
                .await;
        }
        let root = self.root.clone();
        let local_key = self.local_key(Disk::Image, image_key);
        let dirs = tokio::task::spawn_blocking(move || local::rendition_dirs(&root, &local_key))
            .await
            .map_err(|_| DomainError::Storage)??;
        Ok(dirs
            .into_iter()
            .map(|dir| format!("{prefix}{dir}/{name}"))
            .filter(|path| key(Disk::Image, path).is_ok())
            .collect())
    }

    pub(crate) async fn delete(&self, disk: Disk, path: &str) -> DomainResult<()> {
        let key = key(disk, path)?;
        if self.mode(disk) == StorageMode::S3 {
            let s3 = self.s3()?;
            return match s3
                .send(s3.request(Method::DELETE, key, None)?, StatusCode::NO_CONTENT)
                .await
            {
                Err(DomainError::NotFound) | Ok(_) => Ok(()),
                Err(error) => Err(error),
            };
        }
        let root = self.root.clone();
        let key = self.local_key(disk, key);
        tokio::task::spawn_blocking(move || local::delete(&root, &key))
            .await
            .map_err(|_| DomainError::Storage)?
    }
}

pub(super) fn key(disk: Disk, path: &str) -> DomainResult<&str> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let prefix = match disk {
        Disk::Image | Disk::SystemImage => "uploads/images/",
        Disk::Attachment => "uploads/files/",
        Disk::Import => "uploads/files/imports/",
    };
    if !path.starts_with(prefix)
        || path.len() > 1024
        || path.contains(['\\', '%', '?', '#'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|p| p.len() > 255 || matches!(p, "" | "." | "..") || p.starts_with(".upload-"))
    {
        return Err(DomainError::NotFound);
    }
    Ok(path)
}

pub(super) fn http_date(time: SystemTime) -> Option<String> {
    let time = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    // httpdate has a four-digit year range.
    (time.as_secs() < 253_402_300_800).then(|| httpdate::fmt_http_date(SystemTime::UNIX_EPOCH + time))
}

pub(crate) fn upload_folder(prefix: &str, abbreviated_month: bool) -> String {
    let now = time::OffsetDateTime::now_utc();
    let month = now.month();
    if abbreviated_month {
        format!(
            "{prefix}/{:04}-{:02}-{:.3}",
            now.year(),
            u8::from(month),
            month.to_string()
        )
    } else {
        format!("{prefix}/{:04}-{:02}", now.year(), u8::from(month))
    }
}

pub(crate) fn nonce(len: usize) -> String {
    Alphanumeric.sample_string(&mut rand::rng(), len)
}

/// Representation metadata from the opened file or S3 HEAD.
#[derive(Clone, Debug)]
pub struct ObjectMeta {
    /// Representation length, not the range length.
    pub len: u64,
    /// Entity tag, including quotes when supplied.
    pub etag: Option<String>,
    /// Last-Modified as an HTTP date.
    pub last_modified: Option<String>,
}

enum Source {
    File(tokio::fs::File),
    S3(Arc<S3>, String),
}

/// An opened object. Local reads use the same file descriptor for sniffing and streaming.
pub struct StoredObject {
    pub(crate) meta: ObjectMeta,
    source: Source,
}

/// Read stream for an authorized object or range.
pub type ObjectReader = Box<dyn AsyncRead + Send + Unpin>;

impl StoredObject {
    /// Returns metadata for the full selected representation.
    pub fn metadata(&self) -> &ObjectMeta {
        &self.meta
    }

    /// Reads only the leading bytes, independently of any requested response range.
    pub async fn prefix(&mut self, max: u64) -> DomainResult<Vec<u8>> {
        let len = max.min(self.meta.len);
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut bytes = Vec::new();
        let mut reader: Box<dyn AsyncRead + Send + Unpin + '_> = match &mut self.source {
            Source::File(file) => {
                file.rewind().await.map_err(|_| DomainError::Storage)?;
                Box::new(file.take(len))
            }
            Source::S3(s3, key) => remote_reader(s3, key, &self.meta, Some((0, len - 1)), len).await?,
        };
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| DomainError::Storage)?;
        if bytes.len() as u64 != len {
            return Err(DomainError::Storage);
        }
        Ok(bytes)
    }

    /// Consumes the object to stream all bytes or an inclusive byte interval.
    pub async fn reader(self, range: Option<(u64, u64)>) -> DomainResult<ObjectReader> {
        let len = match range {
            Some((start, end)) if start <= end && end < self.meta.len => end - start + 1,
            Some(_) => return Err(DomainError::Invalid("invalid object range")),
            None => self.meta.len,
        };
        match self.source {
            Source::File(mut file) => {
                file.seek(std::io::SeekFrom::Start(range.map_or(0, |(start, _)| start)))
                    .await
                    .map_err(|_| DomainError::Storage)?;
                Ok(Box::new(file.take(len)))
            }
            Source::S3(s3, key) => remote_reader(&s3, &key, &self.meta, range, len).await,
        }
    }
}

async fn remote_reader(
    s3: &S3,
    key: &str,
    meta: &ObjectMeta,
    range: Option<(u64, u64)>,
    len: u64,
) -> DomainResult<ObjectReader> {
    let mut req = s3.request(Method::GET, key, None)?;
    if let Some(tag) = &meta.etag {
        req = req.header(header::IF_MATCH, tag);
    }
    let response = if let Some((start, end)) = range {
        let resp = s3
            .send(
                req.header(header::RANGE, format!("bytes={start}-{end}")),
                StatusCode::PARTIAL_CONTENT,
            )
            .await?;
        let expected = format!("bytes {start}-{end}/{}", meta.len);
        if resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|h| h.to_str().ok())
            != Some(expected.as_str())
        {
            return Err(DomainError::Storage);
        }
        resp
    } else {
        s3.send(req, StatusCode::OK).await?
    };
    if response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<u64>().ok())
        != Some(len)
    {
        return Err(DomainError::Storage);
    }
    Ok(Box::new(
        StreamReader::new(response.bytes_stream().map_err(s3::io_error)).take(len),
    ))
}
