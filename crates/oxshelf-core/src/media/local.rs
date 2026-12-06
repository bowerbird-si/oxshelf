use std::{
    fs::File,
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    path::Path,
};

use rand::distr::{Alphanumeric, SampleString};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, FileType, Mode, OFlags},
};
use tokio::io::AsyncRead;

use super::storage::ObjectMeta;
use crate::{DomainError, DomainResult};

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn lookup(error: rustix::io::Errno) -> DomainError {
    match error {
        rustix::io::Errno::NOENT | rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => {
            DomainError::NotFound
        }
        _ => DomainError::Storage,
    }
}

fn parent<'a>(root: &Path, key: &'a str, create: bool) -> DomainResult<(OwnedFd, &'a str)> {
    let (parent, name) = key.rsplit_once('/').ok_or(DomainError::NotFound)?;
    let mut fd = fs::open(root, DIR, Mode::empty()).map_err(lookup)?;
    for segment in parent.split('/') {
        if create {
            match fs::mkdirat(&fd, segment, Mode::from_bits_truncate(0o755)) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(lookup(error)),
            }
        }
        fd = fs::openat(&fd, segment, DIR, Mode::empty()).map_err(lookup)?;
    }
    Ok((fd, name))
}

pub(super) fn open(root: &Path, key: &str) -> DomainResult<(File, ObjectMeta)> {
    let (parent, name) = parent(root, key, false)?;
    let file = File::from(fs::openat(&parent, name, READ, Mode::empty()).map_err(lookup)?);
    let meta = file.metadata().map_err(|_| DomainError::Storage)?;
    if !meta.is_file() {
        return Err(DomainError::NotFound);
    }
    let etag = format!(
        "\"{:x}-{:x}-{:x}-{:x}-{:x}-{:x}-{:x}\"",
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    );
    let last_modified = meta.modified().ok().and_then(super::storage::http_date);
    Ok((
        file,
        ObjectMeta {
            len: meta.len(),
            etag: Some(etag),
            last_modified,
        },
    ))
}

fn require_regular(parent: &OwnedFd, name: &str) -> DomainResult<bool> {
    match fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => Ok(true),
        Ok(_) => Err(DomainError::NotFound),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(err) => Err(lookup(err)),
    }
}

struct Pending {
    parent: OwnedFd,
    name: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::unlinkat(&self.parent, &self.name, AtFlags::empty());
    }
}

pub(super) async fn put(
    root: &Path,
    key: &str,
    data: impl AsyncRead + Unpin,
    len: u64,
    public: bool,
) -> DomainResult<()> {
    // The operator-selected app root must exist. "storage" is an ordinary child,
    // opened relative to the app root just like every untrusted path component.
    let (parent, name) = parent(root, key, true)?;
    require_regular(&parent, name)?;
    let temp = format!(".upload-{}", Alphanumeric.sample_string(&mut rand::rng(), 24));
    let mode = if public { 0o644 } else { 0o600 };
    let fd = fs::openat(
        &parent,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(mode),
    )
    .map_err(lookup)?;
    let pending = Pending { parent, name: temp };
    let mut output = tokio::fs::File::from_std(File::from(fd));
    write(&mut output, data, len)
        .await
        .map_err(|_| DomainError::Storage)?;
    fs::renameat(&pending.parent, pending.name.as_str(), &pending.parent, name).map_err(lookup)?;
    Ok(())
}

async fn write(file: &mut tokio::fs::File, data: impl AsyncRead + Unpin, len: u64) -> io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if tokio::io::copy(&mut data.take(len), file).await? != len {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    file.flush().await
}

pub(super) fn delete(root: &Path, key: &str) -> DomainResult<()> {
    let (parent, name) = match parent(root, key, false) {
        Ok(found) => found,
        Err(DomainError::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    if require_regular(&parent, name)? {
        match fs::unlinkat(parent, name, AtFlags::empty()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(lookup(error)),
        }
    }
    Ok(())
}
