//! File cache and sessions with Laravel paths and opaque payloads.
//!
//! The caller owns serialization. To share files with PHP, pass the bytes PHP
//! expects. The stores never interpret PHP-serialized objects.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FOREVER: u64 = 9_999_999_999;

/// The application cache boundary. Expired entries behave as misses.
///
/// ```
/// use oxshelf_cache::{CacheStore, MemoryCache};
/// let cache = MemoryCache::default();
/// cache.forever("answer", b"i:42;")?;
/// assert_eq!(cache.get("answer")?.as_deref(), Some(b"i:42;".as_slice()));
/// # Ok::<(), std::io::Error>(())
/// ```
pub trait CacheStore: Send + Sync {
    /// Reads an unexpired payload.
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>>;
    /// Stores bytes for a duration. A zero TTL forgets the key.
    fn put(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<()>;
    /// Stores bytes without expiry.
    fn forever(&self, key: &str, value: &[u8]) -> io::Result<()>;
    /// Removes a cached key, if present.
    fn forget(&self, key: &str) -> io::Result<()>;
    /// Removes all entries in this store.
    fn flush(&self) -> io::Result<()>;

    /// Computes and stores a value on a miss. Concurrent misses may both compute.
    fn remember(
        &self,
        key: &str,
        ttl: Duration,
        load: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<Vec<u8>>
    where
        Self: Sized,
    {
        if let Some(value) = self.get(key)? {
            return Ok(value);
        }
        let value = load()?;
        self.put(key, &value, ttl)?;
        Ok(value)
    }
}

/// Cache using Laravel's `storage/framework/cache/data` wire layout.
///
/// The configured directory is owned by the application. Keys are SHA-1
/// sharded and files start with a 10-digit Unix expiry, followed by the value.
pub struct FileCache {
    root: PathBuf,
}

impl FileCache {
    /// Uses an application-controlled directory, creating shards on write.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, key: &str) -> PathBuf {
        let hash = hex::encode(Sha1::digest(key.as_bytes()));
        self.root.join(&hash[..2]).join(&hash[2..4]).join(hash)
    }

    fn write(&self, key: &str, payload: &[u8], expiry: u64) -> io::Result<()> {
        atomic_write(&self.path(key), &[format!("{expiry:010}").as_bytes(), payload])
    }
}

impl CacheStore for FileCache {
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let path = self.path(key);
        reject_symlink(&path)?;
        let Some(mut bytes) = optional(fs::read(path))? else {
            return Ok(None);
        };
        let expiry = bytes
            .get(..10)
            .filter(|header| header.iter().all(u8::is_ascii_digit))
            .and_then(|header| std::str::from_utf8(header).ok())
            .and_then(|header| header.parse::<u64>().ok());
        if expiry.is_none_or(|expiry| expiry != FOREVER && expiry <= unix_seconds()) {
            return Ok(None);
        }
        Ok(Some(bytes.split_off(10)))
    }

    fn put(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<()> {
        if ttl.is_zero() {
            return self.forget(key);
        }
        self.write(
            key,
            value,
            unix_seconds().saturating_add(ttl.as_secs().max(1)).min(FOREVER),
        )
    }

    fn forever(&self, key: &str, value: &[u8]) -> io::Result<()> {
        self.write(key, value, FOREVER)
    }

    fn forget(&self, key: &str) -> io::Result<()> {
        optional(fs::remove_file(self.path(key))).map(|_| ())
    }

    fn flush(&self) -> io::Result<()> {
        for entry in optional(fs::read_dir(&self.root))?.into_iter().flatten() {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && entry.file_type()?.is_dir()
            {
                optional(fs::remove_dir_all(entry.path()))?;
            }
        }
        Ok(())
    }
}

struct Entry {
    payload: Vec<u8>,
    expiry: Option<SystemTime>,
}

/// Process-local cache useful in tests.
#[derive(Default)]
pub struct MemoryCache {
    entries: Mutex<HashMap<String, Entry>>,
}

impl MemoryCache {
    fn write(&self, key: &str, value: &[u8], expiry: Option<SystemTime>) -> io::Result<()> {
        self.entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?
            .insert(
                key.to_owned(),
                Entry {
                    payload: value.to_vec(),
                    expiry,
                },
            );
        Ok(())
    }
}

impl CacheStore for MemoryCache {
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let Some(entry) = entries.get(key) else {
            return Ok(None);
        };
        if entry.expiry.is_some_and(|expiry| expiry <= SystemTime::now()) {
            entries.remove(key);
            return Ok(None);
        }
        Ok(Some(entry.payload.clone()))
    }

    fn put(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<()> {
        if ttl.is_zero() {
            return self.forget(key);
        }
        let expiry = SystemTime::now()
            .checked_add(ttl)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache TTL out of range"))?;
        self.write(key, value, Some(expiry))
    }

    fn forever(&self, key: &str, value: &[u8]) -> io::Result<()> {
        self.write(key, value, None)
    }

    fn forget(&self, key: &str) -> io::Result<()> {
        self.entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?
            .remove(key);
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?
            .clear();
        Ok(())
    }
}

/// The application session boundary, operating on opaque bytes.
pub trait SessionStore: Send + Sync {
    /// Reads a live session. Reads do not refresh its lifetime.
    fn read(&self, id: &str) -> io::Result<Option<Vec<u8>>>;
    /// Writes a session and refreshes its lifetime.
    fn write(&self, id: &str, payload: &[u8]) -> io::Result<()>;
    /// Refreshes a live session's lifetime without creating or replacing its contents.
    ///
    /// ```
    /// use oxshelf_cache::{FileSessions, SessionStore};
    /// let dir = tempfile::tempdir()?;
    /// let sessions = FileSessions::new(dir.path(), std::time::Duration::from_secs(60));
    /// assert!(!sessions.refresh("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?);
    /// # Ok::<(), std::io::Error>(())
    /// ```
    fn refresh(&self, id: &str) -> io::Result<bool>;
    /// Destroys a session, if present.
    fn destroy(&self, id: &str) -> io::Result<()>;
    /// Destroys live sessions accepted by `predicate` (given session ID and raw bytes)
    /// and returns how many were removed.
    fn destroy_where(&self, predicate: &(dyn Fn(&str, &[u8]) -> bool + Sync)) -> io::Result<usize> {
        let _ = predicate;
        Ok(0)
    }
    /// Deletes expired sessions and returns a count.
    fn gc(&self) -> io::Result<usize>;
}

/// Laravel-style session files named by 40-character alphanumeric IDs.
///
/// Use a dedicated application-controlled directory. Run GC outside concurrent
/// session writes if a strict no-lost-refresh guarantee is needed.
pub struct FileSessions {
    root: PathBuf,
    lifetime: Duration,
}

impl FileSessions {
    /// Sets the session directory and inactivity lifetime.
    pub fn new(root: impl Into<PathBuf>, lifetime: Duration) -> Self {
        Self {
            root: root.into(),
            lifetime,
        }
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session ID"));
        }
        Ok(self.root.join(id))
    }

    fn expired(&self, meta: &fs::Metadata) -> io::Result<bool> {
        Ok(SystemTime::now()
            .duration_since(meta.modified()?)
            .unwrap_or_default()
            >= self.lifetime)
    }
}

impl SessionStore for FileSessions {
    fn read(&self, id: &str) -> io::Result<Option<Vec<u8>>> {
        let path = self.path(id)?;
        reject_symlink(&path)?;
        let Some(mut file) = optional(fs::File::open(path))? else {
            return Ok(None);
        };
        if self.expired(&file.metadata()?)? {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut file, &mut bytes)?;
        Ok(Some(bytes))
    }

    fn write(&self, id: &str, payload: &[u8]) -> io::Result<()> {
        atomic_write(&self.path(id)?, &[payload])
    }

    fn refresh(&self, id: &str) -> io::Result<bool> {
        let path = self.path(id)?;
        reject_symlink(&path)?;
        let Some(file) = optional(fs::OpenOptions::new().write(true).open(path))? else {
            return Ok(false);
        };
        if self.expired(&file.metadata()?)? {
            return Ok(false);
        }
        // Touch the opened inode. This cannot recreate the path after removal.
        file.set_modified(SystemTime::now())?;
        Ok(true)
    }

    fn destroy(&self, id: &str) -> io::Result<()> {
        optional(fs::remove_file(self.path(id)?)).map(|_| ())
    }

    fn destroy_where(&self, predicate: &(dyn Fn(&str, &[u8]) -> bool + Sync)) -> io::Result<usize> {
        let mut count = 0;
        for entry in optional(fs::read_dir(&self.root))?.into_iter().flatten() {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| valid_id(id)) else {
                continue;
            };
            let path = entry.path();
            let Some(meta) = optional(fs::symlink_metadata(&path))? else {
                continue;
            };
            if !meta.is_file() || self.expired(&meta)? {
                continue;
            }
            let Some(bytes) = optional(fs::read(&path))? else {
                continue;
            };
            if predicate(id, &bytes) && optional(fs::remove_file(&path))?.is_some() {
                count += 1;
            }
        }
        Ok(count)
    }

    fn gc(&self) -> io::Result<usize> {
        let mut count = 0;
        for entry in optional(fs::read_dir(&self.root))?.into_iter().flatten() {
            let entry = entry?;
            if !entry.file_name().to_str().is_some_and(valid_id) {
                continue;
            }
            if let Some(meta) = optional(fs::symlink_metadata(entry.path()))?
                && meta.is_file()
                && self.expired(&meta)?
                && optional(fs::remove_file(entry.path()))?.is_some()
            {
                count += 1;
            }
        }
        Ok(count)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn optional<T>(value: io::Result<T>) -> io::Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// Ancestors are trusted and writable only by the app. Its own writes publish
// regular files by rename, so checking the final component is sufficient here.
fn reject_symlink(path: &Path) -> io::Result<()> {
    if optional(fs::symlink_metadata(path))?.is_some_and(|meta| meta.is_symlink()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symbolic link",
        ));
    }
    Ok(())
}

fn atomic_write(path: &Path, parts: &[&[u8]]) -> io::Result<()> {
    reject_symlink(path)?;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent directory"))?;
    fs::create_dir_all(dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    for part in parts {
        temporary.write_all(part)?;
    }
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laravel_wire_layout_and_expiry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = FileCache::new(dir.path());
        store.forever("abc", b"i:42;")?;
        let path = dir.path().join("a9/99/a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(fs::read(&path)?, b"9999999999i:42;");
        fs::write(&path, b"0000000001i:42;")?;
        assert_eq!(store.get("abc")?, None);
        let ttl = Duration::from_secs(60);
        assert_eq!(store.remember("abc", ttl, || Ok(b"i:43;".to_vec()))?, b"i:43;");
        assert_eq!(
            store.remember("abc", ttl, || Err(io::Error::other("already cached")))?,
            b"i:43;"
        );
        store.flush()?;
        assert_eq!(store.get("abc")?, None);
        Ok(())
    }

    #[test]
    fn session_lifetime_and_gc() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let id = "a".repeat(40);
        let store = FileSessions::new(dir.path(), Duration::from_secs(60));
        store.write(&id, b"session")?;
        assert_eq!(store.read(&id)?.as_deref(), Some(b"session".as_slice()));
        assert!(store.write("../escape", b"").is_err());
        let expired = FileSessions::new(dir.path(), Duration::ZERO);
        assert_eq!(expired.read(&id)?, None);
        assert_eq!(expired.gc()?, 1);
        assert_eq!(store.read(&id)?, None);

        let keep = "b".repeat(40);
        let drop_id = "c".repeat(40);
        store.write(&keep, b"keep-user")?;
        store.write(&drop_id, b"drop-user")?;
        let removed = store.destroy_where(&|sid, payload| sid != keep && payload == b"drop-user")?;
        assert_eq!(removed, 1);
        assert_eq!(store.read(&keep)?.as_deref(), Some(b"keep-user".as_slice()));
        assert_eq!(store.read(&drop_id)?, None);
        Ok(())
    }

    #[test]
    fn memory_zero_ttl_forgets() -> io::Result<()> {
        let store = MemoryCache::default();
        store.forever("k", b"v")?;
        store.put("k", b"", Duration::ZERO)?;
        assert_eq!(store.get("k")?, None);
        Ok(())
    }

    #[test]
    fn memory_rejects_overflowing_ttl() -> io::Result<()> {
        let store = MemoryCache::default();
        store.forever("k", b"existing")?;
        assert_eq!(
            store.put("k", b"new", Duration::MAX).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(store.get("k")?.as_deref(), Some(b"existing".as_slice()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cache_and_sessions_reject_final_symlinks() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir()?;
        let cache = FileCache::new(dir.path().join("cache"));
        let cache_path = cache.path("key");
        fs::create_dir_all(cache_path.parent().unwrap())?;
        let sessions_path = dir.path().join("sessions");
        fs::create_dir(&sessions_path)?;
        let sessions = FileSessions::new(&sessions_path, Duration::from_secs(60));
        let id = "a".repeat(40);
        let session_path = sessions_path.join(&id);

        let target = dir.path().join("target");
        let original = b"9999999999private fixture";
        fs::write(&target, original)?;
        symlink(&target, &cache_path)?;
        symlink(&target, &session_path)?;
        for error in [
            cache.get("key").unwrap_err(),
            cache.forever("key", b"cache").unwrap_err(),
            sessions.read(&id).unwrap_err(),
            sessions.write(&id, b"session").unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        assert!(fs::symlink_metadata(cache_path)?.is_symlink());
        assert!(fs::symlink_metadata(session_path)?.is_symlink());
        assert_eq!(fs::read(target)?, original);
        Ok(())
    }
}
