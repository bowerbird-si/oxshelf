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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FOREVER: u64 = 9_999_999_999;
static PULL_CLAIM_SEQ: AtomicU64 = AtomicU64::new(0);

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
    /// Atomically reads and removes an unexpired payload (single-use consumption).
    fn pull(&self, key: &str) -> io::Result<Option<Vec<u8>>>;
    /// Atomically inserts bytes for `ttl` only if no unexpired entry exists for `key`.
    ///
    /// Returns `Ok(true)` when inserted, `Ok(false)` when an unexpired entry already existed
    /// (or `ttl` is zero).
    fn add(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<bool>;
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
    io_lock: Mutex<()>,
}

impl FileCache {
    /// Uses an application-controlled directory, creating shards on write.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            io_lock: Mutex::new(()),
        }
    }

    fn path(&self, key: &str) -> PathBuf {
        let hash = hex::encode(Sha1::digest(key.as_bytes()));
        self.root.join(&hash[..2]).join(&hash[2..4]).join(hash)
    }

    fn write(&self, key: &str, payload: &[u8], expiry: u64) -> io::Result<()> {
        atomic_write(&self.path(key), &[format!("{expiry:010}").as_bytes(), payload])
    }
}

fn parse_unexpired_payload(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    let expiry = bytes
        .get(..10)
        .filter(|header| header.iter().all(u8::is_ascii_digit))
        .and_then(|header| std::str::from_utf8(header).ok())
        .and_then(|header| header.parse::<u64>().ok());
    if expiry.is_none_or(|expiry| expiry != FOREVER && expiry <= unix_seconds()) {
        return None;
    }
    Some(bytes.split_off(10))
}

/// Atomically moves `path` to a unique claim file in the same directory, reads it and removes it.
///
/// Only one caller (across threads and processes) can rename a given directory entry, so the
/// claimant owns the bytes exclusively. A symlink planted at `path` is refused, never followed.
fn claim_and_read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    reject_symlink(path)?;
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let seq = PULL_CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    let claimed = parent.join(format!(".pull-{}-{seq}.tmp", std::process::id()));
    match fs::rename(path, &claimed) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let read_result = match fs::symlink_metadata(&claimed) {
        Ok(meta) if meta.file_type().is_file() => fs::read(&claimed),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing non-regular cache entry",
        )),
        Err(err) => Err(err),
    };
    let _ = fs::remove_file(&claimed);
    read_result.map(Some)
}

/// Replaces an entry already observed as expired with `ours`, without ever deleting a fresh entry.
///
/// The expired entry is claimed by renaming it away rather than unlinking `path` blindly: another
/// process may have replaced it with a fresh entry after the expiry check. When the claimed bytes
/// turn out to be unexpired, they are restored and this caller loses the race.
fn replace_expired_entry(path: &Path, dir: &Path, ours: tempfile::NamedTempFile) -> io::Result<bool> {
    if let Some(claimed) = claim_and_read(path)?
        && parse_unexpired_payload(claimed.clone()).is_some()
    {
        let mut restore = tempfile::NamedTempFile::new_in(dir)?;
        restore.write_all(&claimed)?;
        return match restore.persist_noclobber(path) {
            Ok(_) => Ok(false),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(err.error),
        };
    }
    match ours.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err.error),
    }
}

fn read_unexpired_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    reject_symlink(path)?;
    let Some(bytes) = optional(fs::read(path))? else {
        return Ok(None);
    };
    Ok(parse_unexpired_payload(bytes))
}

impl CacheStore for FileCache {
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        read_unexpired_file(&self.path(key))
    }

    fn pull(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let path = self.path(key);
        let Some(bytes) = claim_and_read(&path)? else {
            return Ok(None);
        };
        Ok(parse_unexpired_payload(bytes))
    }

    fn add(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<bool> {
        if ttl.is_zero() {
            return Ok(false);
        }
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let path = self.path(key);
        reject_symlink(&path)?;
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent directory"))?;
        fs::create_dir_all(dir)?;

        // Round sub-second TTLs up so the entry lives at least `ttl` (replay caches rely on it).
        let ttl_secs = ttl
            .as_secs()
            .saturating_add(u64::from(ttl.subsec_nanos() > 0))
            .max(1);
        let expiry = unix_seconds().saturating_add(ttl_secs).min(FOREVER);
        let header = format!("{expiry:010}");
        let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
        temporary.write_all(header.as_bytes())?;
        temporary.write_all(value)?;

        match temporary.persist_noclobber(&path) {
            Ok(_) => Ok(true),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                if read_unexpired_file(&path)?.is_some() {
                    return Ok(false);
                }
                replace_expired_entry(&path, dir, err.file)
            }
            Err(err) => Err(err.error),
        }
    }

    fn put(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<()> {
        if ttl.is_zero() {
            return self.forget(key);
        }
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        self.write(
            key,
            value,
            unix_seconds().saturating_add(ttl.as_secs().max(1)).min(FOREVER),
        )
    }

    fn forever(&self, key: &str, value: &[u8]) -> io::Result<()> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        self.write(key, value, FOREVER)
    }

    fn forget(&self, key: &str) -> io::Result<()> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        optional(fs::remove_file(self.path(key))).map(|_| ())
    }

    fn flush(&self) -> io::Result<()> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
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

    fn pull(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let Some(entry) = entries.remove(key) else {
            return Ok(None);
        };
        if entry.expiry.is_some_and(|expiry| expiry <= SystemTime::now()) {
            return Ok(None);
        }
        Ok(Some(entry.payload))
    }

    fn add(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<bool> {
        if ttl.is_zero() {
            return Ok(false);
        }
        let now = SystemTime::now();
        let expiry = now
            .checked_add(ttl)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache TTL out of range"))?;
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        if entries
            .get(key)
            .is_some_and(|entry| entry.expiry.is_none_or(|exp| exp > now))
        {
            return Ok(false);
        }
        entries.insert(
            key.to_owned(),
            Entry {
                payload: value.to_vec(),
                expiry: Some(expiry),
            },
        );
        Ok(true)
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
            cache.pull("key").unwrap_err(),
            cache.add("key", b"cache", Duration::from_secs(10)).unwrap_err(),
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

    #[test]
    fn atomic_pull_and_add_semantics_and_concurrency() -> io::Result<()> {
        use std::sync::Arc;

        // MemoryCache single-use pull and insert-if-absent add.
        let mem = Arc::new(MemoryCache::default());
        assert!(mem.add("replay:1", b"v1", Duration::from_secs(60))?);
        assert!(!mem.add("replay:1", b"v2", Duration::from_secs(60))?);
        assert_eq!(mem.pull("replay:1")?.as_deref(), Some(b"v1".as_slice()));
        assert_eq!(mem.pull("replay:1")?, None);
        assert!(mem.add("replay:1", b"v3", Duration::from_secs(60))?);
        assert!(!mem.add("zero", b"v", Duration::ZERO)?);

        // FileCache single-use pull, expired replacement, and concurrent race.
        let dir = tempfile::tempdir()?;
        let file = Arc::new(FileCache::new(dir.path()));
        assert!(file.add("replay:f1", b"v1", Duration::from_secs(60))?);
        assert!(!file.add("replay:f1", b"v2", Duration::from_secs(60))?);
        assert_eq!(file.pull("replay:f1")?.as_deref(), Some(b"v1".as_slice()));
        assert_eq!(file.pull("replay:f1")?, None);

        // Expired FileCache entry can be atomically replaced by add().
        let exp_path = file.path("replay:expired");
        fs::create_dir_all(exp_path.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
        fs::write(&exp_path, b"0000000001old")?;
        assert!(file.add("replay:expired", b"fresh", Duration::from_secs(60))?);
        assert_eq!(file.get("replay:expired")?.as_deref(), Some(b"fresh".as_slice()));

        // Concurrent add() race: exactly one winner.
        let handles: Vec<_> = (0..12)
            .map(|_| {
                let cache = Arc::clone(&file);
                std::thread::spawn(move || cache.add("race:add", b"1", Duration::from_secs(60)))
            })
            .collect();
        let mut wins = 0usize;
        for h in handles {
            if h.join().map_err(|_| io::Error::other("thread panic"))?? {
                wins += 1;
            }
        }
        assert_eq!(wins, 1);

        // Concurrent pull() race: exactly one winner.
        file.put("race:pull", b"secret", Duration::from_secs(60))?;
        let pull_handles: Vec<_> = (0..12)
            .map(|_| {
                let cache = Arc::clone(&file);
                std::thread::spawn(move || cache.pull("race:pull"))
            })
            .collect();
        let mut pull_wins = 0usize;
        for h in pull_handles {
            if h.join()
                .map_err(|_| io::Error::other("thread panic"))??
                .as_deref()
                == Some(b"secret".as_slice())
            {
                pull_wins += 1;
            }
        }
        assert_eq!(pull_wins, 1);
        Ok(())
    }

    #[test]
    fn add_never_deletes_a_fresh_entry_written_after_the_expiry_check() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = FileCache::new(dir.path());
        let path = cache.path("replay:raced");
        let parent = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
        fs::create_dir_all(parent)?;

        // Another process won the race after we saw an expired entry: its fresh entry must survive.
        let fresh = format!("{:010}winner", unix_seconds() + 600);
        fs::write(&path, &fresh)?;
        let mut ours = tempfile::NamedTempFile::new_in(parent)?;
        ours.write_all(format!("{:010}loser", unix_seconds() + 600).as_bytes())?;
        assert!(!replace_expired_entry(&path, parent, ours)?);
        assert_eq!(fs::read(&path)?, fresh.as_bytes());

        // A genuinely expired entry is replaced, and exactly once.
        fs::write(&path, b"0000000001old")?;
        let mut ours = tempfile::NamedTempFile::new_in(parent)?;
        ours.write_all(format!("{:010}new", unix_seconds() + 600).as_bytes())?;
        assert!(replace_expired_entry(&path, parent, ours)?);
        assert_eq!(cache.get("replay:raced")?.as_deref(), Some(b"new".as_slice()));

        // No claim files are left behind.
        let leftovers = fs::read_dir(parent)?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".pull-"))
            .count();
        assert_eq!(leftovers, 0);
        Ok(())
    }

    #[test]
    fn add_rounds_sub_second_ttls_up() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = FileCache::new(dir.path());
        let before = unix_seconds();
        assert!(cache.add("ttl:sub", b"v", Duration::from_millis(1500))?);
        let bytes = fs::read(cache.path("ttl:sub"))?;
        let header = std::str::from_utf8(bytes.get(..10).ok_or_else(|| io::Error::other("short"))?)
            .map_err(io::Error::other)?;
        let expiry: u64 = header.parse().map_err(io::Error::other)?;
        assert!(expiry >= before + 2, "1.5 s TTL must not be truncated to 1 s");
        Ok(())
    }
}
