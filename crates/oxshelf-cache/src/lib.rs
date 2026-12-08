//! File cache and sessions with Laravel paths and opaque payloads.
//!
//! The caller owns serialization. To share files with PHP, pass the bytes PHP
//! expects. The stores never interpret PHP-serialized objects.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FOREVER: u64 = 9_999_999_999;
const BOUNDED_DIR: &str = "_bounded";
#[cfg(not(unix))]
const CACHE_LOCK_FILE: &str = ".cache.lock";
#[cfg(not(unix))]
const SESSIONS_LOCK_FILE: &str = ".sessions.lock";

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
    /// Atomically stores `key` in an isolated bounded `namespace` for `ttl` only if live
    /// entries in `namespace` stay within `max_entries` and `max_bytes` (cumulative payload
    /// bytes) across all workers sharing this store.
    ///
    /// Bounded namespaces are isolated from regular cache keys and from each other: entries
    /// stored via `put_bounded` are consumed only via [`CacheStore::pull_bounded`] with the
    /// same `namespace`.
    ///
    /// Returns `Ok(true)` when admitted and stored, `Ok(false)` when capacity would be exceeded
    /// or `ttl` is zero (leaving any existing entry untouched).
    fn put_bounded(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        ttl: Duration,
        max_entries: usize,
        max_bytes: usize,
    ) -> io::Result<bool>;
    /// Atomically reads and removes an unexpired payload stored in `namespace`, returning
    /// `Ok(None)` if `key` is absent, expired, or not a member of `namespace`.
    fn pull_bounded(&self, namespace: &str, key: &str) -> io::Result<Option<Vec<u8>>>;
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
    /// Removes ONLY expired entries without touching any live or `forever` entry,
    /// returning how many expired entries were deleted.
    fn prune_expired(&self) -> io::Result<usize>;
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

/// Holds both the in-process mutex and the OS advisory lock on a store directory.
///
/// Field declaration order drops `_file` (releasing the OS lock) before `_mem`.
struct StoreLock<'a> {
    _file: File,
    _mem: MutexGuard<'a, ()>,
}

#[cfg(unix)]
fn open_lock_handle(root: &Path, _lock_name: &str, create_root: bool) -> io::Result<Option<File>> {
    if !root.exists() {
        if !create_root {
            return Ok(None);
        }
        fs::create_dir_all(root)?;
    }
    // Lock the store directory inode directly via flock(2) so zero extra dotfiles are
    // created inside Laravel/BookStack's cache or session directories.
    optional(File::open(root))
}

#[cfg(not(unix))]
fn open_lock_handle(root: &Path, lock_name: &str, create_root: bool) -> io::Result<Option<File>> {
    if !root.exists() {
        if !create_root {
            return Ok(None);
        }
        fs::create_dir_all(root)?;
    }
    let lock_path = root.join(lock_name);
    if !create_root && !lock_path.exists() {
        let mut entries = optional(fs::read_dir(root))?;
        let has_entries = entries.as_mut().and_then(Iterator::next).transpose()?.is_some();
        if !has_entries {
            return Ok(None);
        }
    }
    reject_symlink(&lock_path)?;
    Ok(Some(
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)?,
    ))
}

fn acquire_store_lock<'a>(
    root: &Path,
    lock_name: &str,
    io_lock: &'a Mutex<()>,
    create_root: bool,
) -> io::Result<Option<StoreLock<'a>>> {
    let mem = io_lock
        .lock()
        .map_err(|_| io::Error::other("store lock poisoned"))?;
    let Some(file) = open_lock_handle(root, lock_name, create_root)? else {
        return Ok(None);
    };
    file.lock()?;
    Ok(Some(StoreLock {
        _file: file,
        _mem: mem,
    }))
}

/// Cache using Laravel's `storage/framework/cache/data` wire layout.
///
/// The configured directory is owned by the application. Keys are SHA-1
/// sharded and files start with a 10-digit Unix expiry, followed by the value.
/// Operations serialize across threads and processes via an OS file lock.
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

    fn lock(&self, create_root: bool) -> io::Result<Option<StoreLock<'_>>> {
        #[cfg(not(unix))]
        let lock_name = CACHE_LOCK_FILE;
        #[cfg(unix)]
        let lock_name = "";
        acquire_store_lock(&self.root, lock_name, &self.io_lock, create_root)
    }

    fn path(&self, key: &str) -> PathBuf {
        self.path_for_hash(&sha1_hex(key))
    }

    fn path_for_hash(&self, hash: &str) -> PathBuf {
        self.root.join(&hash[..2]).join(&hash[2..4]).join(hash)
    }

    fn bounded_root(&self) -> PathBuf {
        self.root.join(BOUNDED_DIR)
    }

    fn bounded_dir(&self, namespace: &str) -> io::Result<PathBuf> {
        validate_bounded_namespace(namespace)?;
        Ok(self.bounded_root().join(namespace))
    }

    fn bounded_path(&self, namespace: &str, key: &str) -> io::Result<PathBuf> {
        Ok(self.bounded_dir(namespace)?.join(sha1_hex(key)))
    }

    fn write(&self, key: &str, payload: &[u8], expiry: u64) -> io::Result<()> {
        let path = self.path(key);
        reject_symlinks_under(&self.root, &path)?;
        atomic_write(&path, &[format!("{expiry:010}").as_bytes(), payload])
    }

    fn scan_bounded_namespace(
        &self,
        ns_dir: &Path,
        exclude_hash: &str,
        now: u64,
    ) -> io::Result<(usize, usize)> {
        reject_symlinks_under(&self.root, ns_dir)?;
        let Some(dir_meta) = optional(fs::symlink_metadata(ns_dir))? else {
            return Ok((0, 0));
        };
        if !dir_meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing non-directory bounded cache namespace",
            ));
        }
        let mut count = 0usize;
        let mut total_bytes = 0usize;
        for item in optional(fs::read_dir(ns_dir))?.into_iter().flatten() {
            let item = item?;
            let path = item.path();
            let name = item.file_name();
            let Some(meta) = optional(fs::symlink_metadata(&path))? else {
                continue;
            };
            if !meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing non-regular bounded cache entry",
                ));
            }
            if !is_lower_sha1_hex(&name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected file in bounded cache namespace",
                ));
            }
            let mut header = [0u8; 10];
            let Some(mut file) = optional(File::open(&path))? else {
                continue;
            };
            file.read_exact(&mut header).map_err(|err| {
                if err.kind() == io::ErrorKind::UnexpectedEof {
                    io::Error::new(io::ErrorKind::InvalidData, "corrupt bounded cache entry header")
                } else {
                    err
                }
            })?;
            let Some(exp) = parse_expiry_header(&header) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "corrupt bounded cache entry expiry",
                ));
            };
            if !is_expiry_live(Some(exp), now) {
                let _ = optional(fs::remove_file(&path))?;
                continue;
            }
            if name.to_str() != Some(exclude_hash) {
                let payload_len = usize::try_from(meta.len().saturating_sub(10)).unwrap_or(usize::MAX);
                count = count.saturating_add(1);
                total_bytes = total_bytes.saturating_add(payload_len);
            }
        }
        Ok((count, total_bytes))
    }
}

fn sha1_hex(key: &str) -> String {
    hex::encode(Sha1::digest(key.as_bytes()))
}

fn validate_bounded_namespace(namespace: &str) -> io::Result<()> {
    if namespace.is_empty()
        || !namespace
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid cache budget namespace",
        ));
    }
    Ok(())
}

fn parse_expiry_header(header: &[u8]) -> Option<u64> {
    (header.len() == 10 && header.iter().all(u8::is_ascii_digit))
        .then(|| std::str::from_utf8(header).ok())
        .flatten()
        .and_then(|s| s.parse::<u64>().ok())
}

fn is_expiry_live(expiry: Option<u64>, now: u64) -> bool {
    expiry.is_some_and(|exp| exp == FOREVER || exp > now)
}

fn parse_unexpired_payload(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    let expiry = bytes.get(..10).and_then(parse_expiry_header);
    if !is_expiry_live(expiry, unix_seconds()) {
        return None;
    }
    Some(bytes.split_off(10))
}

fn read_regular_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    reject_symlink(path)?;
    let Some(meta) = optional(fs::symlink_metadata(path))? else {
        return Ok(None);
    };
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing non-regular cache entry",
        ));
    }
    optional(fs::read(path))
}

fn is_two_hex(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_sha1_hex(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_lower_sha1_hex(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
}

fn ttl_expiry(ttl: Duration) -> u64 {
    // Round sub-second TTLs up so the entry lives at least `ttl` (replay caches rely on it).
    let ttl_secs = ttl
        .as_secs()
        .saturating_add(u64::from(ttl.subsec_nanos() > 0))
        .max(1);
    unix_seconds().saturating_add(ttl_secs).min(FOREVER)
}

impl CacheStore for FileCache {
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(None);
        };
        let path = self.path(key);
        reject_symlinks_under(&self.root, &path)?;
        let Some(bytes) = read_regular_file(&path)? else {
            return Ok(None);
        };
        match parse_unexpired_payload(bytes) {
            Some(payload) => Ok(Some(payload)),
            None => {
                let _ = optional(fs::remove_file(&path))?;
                Ok(None)
            }
        }
    }

    fn pull(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(None);
        };
        let path = self.path(key);
        reject_symlinks_under(&self.root, &path)?;
        let Some(bytes) = read_regular_file(&path)? else {
            return Ok(None);
        };
        let _ = optional(fs::remove_file(&path))?;
        Ok(parse_unexpired_payload(bytes))
    }

    fn put_bounded(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        ttl: Duration,
        max_entries: usize,
        max_bytes: usize,
    ) -> io::Result<bool> {
        let ns_dir = self.bounded_dir(namespace)?;
        if ttl.is_zero() {
            return Ok(false);
        }
        let Some(_guard) = self.lock(true)? else {
            return Err(io::Error::other("failed to acquire cache lock"));
        };
        let now = unix_seconds();
        let target_hash = sha1_hex(key);
        let (other_count, other_bytes) = self.scan_bounded_namespace(&ns_dir, &target_hash, now)?;
        if other_count >= max_entries || other_bytes.saturating_add(value.len()) > max_bytes {
            return Ok(false);
        }
        let entry_path = ns_dir.join(target_hash);
        reject_symlinks_under(&self.root, &entry_path)?;
        let expiry = ttl_expiry(ttl);
        atomic_write(&entry_path, &[format!("{expiry:010}").as_bytes(), value])?;
        Ok(true)
    }

    fn pull_bounded(&self, namespace: &str, key: &str) -> io::Result<Option<Vec<u8>>> {
        let entry_path = self.bounded_path(namespace, key)?;
        let Some(_guard) = self.lock(false)? else {
            return Ok(None);
        };
        reject_symlinks_under(&self.root, &entry_path)?;
        let Some(mut bytes) = read_regular_file(&entry_path)? else {
            return Ok(None);
        };
        let Some(exp) = bytes.get(..10).and_then(parse_expiry_header) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupt bounded cache entry header",
            ));
        };
        let _ = optional(fs::remove_file(&entry_path))?;
        if let Some(ns_dir) = entry_path.parent() {
            let _ = fs::remove_dir(ns_dir);
        }
        let _ = fs::remove_dir(self.bounded_root());
        if !is_expiry_live(Some(exp), unix_seconds()) {
            return Ok(None);
        }
        Ok(Some(bytes.split_off(10)))
    }

    fn add(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<bool> {
        if ttl.is_zero() {
            return Ok(false);
        }
        let Some(_guard) = self.lock(true)? else {
            return Err(io::Error::other("failed to acquire cache lock"));
        };
        let path = self.path(key);
        reject_symlinks_under(&self.root, &path)?;
        // Under the cross-process lock, inspect any existing entry and atomically rename a fresh
        // temp file directly over an expired entry so no concurrent process ever sees a gap.
        if let Some(bytes) = read_regular_file(&path)?
            && parse_unexpired_payload(bytes).is_some()
        {
            return Ok(false);
        }
        self.write(key, value, ttl_expiry(ttl))?;
        Ok(true)
    }

    fn put(&self, key: &str, value: &[u8], ttl: Duration) -> io::Result<()> {
        if ttl.is_zero() {
            return self.forget(key);
        }
        let Some(_guard) = self.lock(true)? else {
            return Err(io::Error::other("failed to acquire cache lock"));
        };
        self.write(key, value, ttl_expiry(ttl))
    }

    fn forever(&self, key: &str, value: &[u8]) -> io::Result<()> {
        let Some(_guard) = self.lock(true)? else {
            return Err(io::Error::other("failed to acquire cache lock"));
        };
        self.write(key, value, FOREVER)
    }

    fn forget(&self, key: &str) -> io::Result<()> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(());
        };
        let path = self.path(key);
        reject_symlinks_under(&self.root, &path)?;
        optional(fs::remove_file(path)).map(|_| ())
    }

    fn prune_expired(&self) -> io::Result<usize> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(0);
        };
        let now = unix_seconds();
        let mut removed = 0usize;
        for level1 in optional(fs::read_dir(&self.root))?.into_iter().flatten() {
            let level1 = level1?;
            if !is_two_hex(&level1.file_name()) || !level1.file_type()?.is_dir() {
                continue;
            }
            for level2 in optional(fs::read_dir(level1.path()))?.into_iter().flatten() {
                let level2 = level2?;
                if !is_two_hex(&level2.file_name()) || !level2.file_type()?.is_dir() {
                    continue;
                }
                let mut has_remaining = false;
                for item in optional(fs::read_dir(level2.path()))?.into_iter().flatten() {
                    let item = item?;
                    let path = item.path();
                    if !is_sha1_hex(&item.file_name()) {
                        has_remaining = true;
                        continue;
                    }
                    let Some(meta) = optional(fs::symlink_metadata(&path))? else {
                        continue;
                    };
                    if !meta.file_type().is_file() {
                        has_remaining = true;
                        continue;
                    }
                    let mut header = [0u8; 10];
                    let live = match optional(File::open(&path))? {
                        Some(mut file) => match file.read_exact(&mut header) {
                            Ok(()) => is_expiry_live(parse_expiry_header(&header), now),
                            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => false,
                            Err(err) => return Err(err),
                        },
                        None => continue,
                    };
                    if live {
                        has_remaining = true;
                    } else if optional(fs::remove_file(&path))?.is_some() {
                        removed += 1;
                    }
                }
                if !has_remaining {
                    let _ = fs::remove_dir(level2.path());
                }
            }
            let _ = fs::remove_dir(level1.path());
        }
        let bounded_root = self.bounded_root();
        if let Some(meta) = optional(fs::symlink_metadata(&bounded_root))? {
            if !meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing non-directory bounded cache root",
                ));
            }
            for ns_entry in optional(fs::read_dir(&bounded_root))?.into_iter().flatten() {
                let ns_entry = ns_entry?;
                let ns_path = ns_entry.path();
                let Some(ns_meta) = optional(fs::symlink_metadata(&ns_path))? else {
                    continue;
                };
                if !ns_meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "refusing non-directory bounded cache namespace",
                    ));
                }
                if ns_entry
                    .file_name()
                    .to_str()
                    .is_none_or(|name| validate_bounded_namespace(name).is_err())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected namespace in bounded cache root",
                    ));
                }
                let mut has_remaining = false;
                for item in optional(fs::read_dir(&ns_path))?.into_iter().flatten() {
                    let item = item?;
                    let path = item.path();
                    let Some(meta) = optional(fs::symlink_metadata(&path))? else {
                        continue;
                    };
                    if !meta.file_type().is_file() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "refusing non-regular bounded cache entry",
                        ));
                    }
                    if !is_lower_sha1_hex(&item.file_name()) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unexpected file in bounded cache namespace",
                        ));
                    }
                    let mut header = [0u8; 10];
                    let Some(mut file) = optional(File::open(&path))? else {
                        continue;
                    };
                    file.read_exact(&mut header).map_err(|err| {
                        if err.kind() == io::ErrorKind::UnexpectedEof {
                            io::Error::new(io::ErrorKind::InvalidData, "corrupt bounded cache entry header")
                        } else {
                            err
                        }
                    })?;
                    let Some(exp) = parse_expiry_header(&header) else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "corrupt bounded cache entry expiry",
                        ));
                    };
                    if !is_expiry_live(Some(exp), now) {
                        if optional(fs::remove_file(&path))?.is_some() {
                            removed += 1;
                        }
                    } else {
                        has_remaining = true;
                    }
                }
                if !has_remaining {
                    let _ = fs::remove_dir(&ns_path);
                }
            }
            let _ = fs::remove_dir(&bounded_root);
        }
        Ok(removed)
    }

    fn flush(&self) -> io::Result<()> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(());
        };
        for entry in optional(fs::read_dir(&self.root))?.into_iter().flatten() {
            let entry = entry?;
            let is_shard = is_two_hex(&entry.file_name()) && entry.file_type()?.is_dir();
            let is_bounded = entry.file_name() == BOUNDED_DIR && entry.file_type()?.is_dir();
            if is_shard || is_bounded {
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

#[derive(Default)]
struct MemoryState {
    entries: HashMap<String, Entry>,
    bounded: HashMap<String, HashMap<String, Entry>>,
}

/// Process-local cache useful in tests.
#[derive(Default)]
pub struct MemoryCache {
    state: Mutex<MemoryState>,
}

impl MemoryCache {
    fn write(&self, key: &str, value: &[u8], expiry: Option<SystemTime>) -> io::Result<()> {
        self.state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?
            .entries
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
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let Some(entry) = state.entries.get(key) else {
            return Ok(None);
        };
        if entry.expiry.is_some_and(|expiry| expiry <= SystemTime::now()) {
            state.entries.remove(key);
            return Ok(None);
        }
        Ok(Some(entry.payload.clone()))
    }

    fn pull(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let Some(entry) = state.entries.remove(key) else {
            return Ok(None);
        };
        if entry.expiry.is_some_and(|expiry| expiry <= SystemTime::now()) {
            return Ok(None);
        }
        Ok(Some(entry.payload))
    }

    fn put_bounded(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        ttl: Duration,
        max_entries: usize,
        max_bytes: usize,
    ) -> io::Result<bool> {
        validate_bounded_namespace(namespace)?;
        if ttl.is_zero() {
            return Ok(false);
        }
        let now = SystemTime::now();
        let expiry = now
            .checked_add(ttl)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache TTL out of range"))?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let ns_entries = state.bounded.entry(namespace.to_owned()).or_default();
        ns_entries.retain(|_, entry| entry.expiry.is_none_or(|exp| exp > now));
        let mut other_count = 0usize;
        let mut other_bytes = 0usize;
        for (existing_key, entry) in ns_entries.iter() {
            if existing_key != key {
                other_count = other_count.saturating_add(1);
                other_bytes = other_bytes.saturating_add(entry.payload.len());
            }
        }
        if other_count >= max_entries || other_bytes.saturating_add(value.len()) > max_bytes {
            if ns_entries.is_empty() {
                state.bounded.remove(namespace);
            }
            return Ok(false);
        }
        ns_entries.insert(
            key.to_owned(),
            Entry {
                payload: value.to_vec(),
                expiry: Some(expiry),
            },
        );
        Ok(true)
    }

    fn pull_bounded(&self, namespace: &str, key: &str) -> io::Result<Option<Vec<u8>>> {
        validate_bounded_namespace(namespace)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let Some(ns_entries) = state.bounded.get_mut(namespace) else {
            return Ok(None);
        };
        let entry = ns_entries.remove(key);
        if ns_entries.is_empty() {
            state.bounded.remove(namespace);
        }
        let Some(entry) = entry else {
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
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        if state
            .entries
            .get(key)
            .is_some_and(|entry| entry.expiry.is_none_or(|exp| exp > now))
        {
            return Ok(false);
        }
        state.entries.insert(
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
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        state.entries.remove(key);
        Ok(())
    }

    fn prune_expired(&self) -> io::Result<usize> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        let now = SystemTime::now();
        let mut removed = 0usize;
        let before = state.entries.len();
        state
            .entries
            .retain(|_, entry| entry.expiry.is_none_or(|exp| exp > now));
        removed = removed.saturating_add(before.saturating_sub(state.entries.len()));
        state.bounded.retain(|_, ns_entries| {
            let before_ns = ns_entries.len();
            ns_entries.retain(|_, entry| entry.expiry.is_none_or(|exp| exp > now));
            removed = removed.saturating_add(before_ns.saturating_sub(ns_entries.len()));
            !ns_entries.is_empty()
        });
        Ok(removed)
    }

    fn flush(&self) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("cache lock poisoned"))?;
        state.entries.clear();
        state.bounded.clear();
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
    /// Atomically rotates a live session `old_id` to `new_id` with `payload`.
    ///
    /// Implementations MUST perform the liveness check and successor write under a single
    /// store synchronization boundary so concurrent invalidation (`destroy`, `destroy_where`,
    /// or `gc`) can never be resurrected. When `old_id == new_id`, this atomically updates
    /// and refreshes the existing live session without removing it.
    ///
    /// Returns `Ok(true)` when `old_id` was still live (present and unexpired), `new_id` was
    /// written, and `old_id` was removed (if different). Returns `Ok(false)` when `old_id` was
    /// already invalidated, missing, or expired, leaving `new_id` unwritten.
    fn rotate(&self, old_id: &str, new_id: &str, payload: &[u8]) -> io::Result<bool>;
    /// Atomically writes `payload` and refreshes lifetime for `id` ONLY if `id` is still live.
    ///
    /// Implemented as a single conditional store operation via [`SessionStore::rotate`].
    fn write_if_live(&self, id: &str, payload: &[u8]) -> io::Result<bool> {
        self.rotate(id, id, payload)
    }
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
/// Use a dedicated application-controlled directory. Operations synchronize across
/// threads and processes via an OS advisory file lock so session rotation cannot
/// resurrect a session invalidated concurrently.
pub struct FileSessions {
    root: PathBuf,
    lifetime: Duration,
    io_lock: Mutex<()>,
}

impl FileSessions {
    /// Sets the session directory and inactivity lifetime.
    pub fn new(root: impl Into<PathBuf>, lifetime: Duration) -> Self {
        Self {
            root: root.into(),
            lifetime,
            io_lock: Mutex::new(()),
        }
    }

    fn lock(&self, create_root: bool) -> io::Result<Option<StoreLock<'_>>> {
        #[cfg(not(unix))]
        let lock_name = SESSIONS_LOCK_FILE;
        #[cfg(unix)]
        let lock_name = "";
        acquire_store_lock(&self.root, lock_name, &self.io_lock, create_root)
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
        let Some(_guard) = self.lock(false)? else {
            return Ok(None);
        };
        reject_symlink(&path)?;
        let Some(mut file) = optional(File::open(path))? else {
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
        let path = self.path(id)?;
        let Some(_guard) = self.lock(true)? else {
            return Err(io::Error::other("failed to acquire session lock"));
        };
        atomic_write(&path, &[payload])
    }

    fn refresh(&self, id: &str) -> io::Result<bool> {
        let path = self.path(id)?;
        let Some(_guard) = self.lock(false)? else {
            return Ok(false);
        };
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

    fn rotate(&self, old_id: &str, new_id: &str, payload: &[u8]) -> io::Result<bool> {
        let old_path = self.path(old_id)?;
        let new_path = self.path(new_id)?;
        let Some(_guard) = self.lock(false)? else {
            return Ok(false);
        };
        reject_symlink(&old_path)?;
        reject_symlink(&new_path)?;
        let Some(meta) = optional(fs::symlink_metadata(&old_path))? else {
            return Ok(false);
        };
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing non-regular session file",
            ));
        }
        if self.expired(&meta)? {
            return Ok(false);
        }
        atomic_write(&new_path, &[payload])?;
        if old_id != new_id {
            let _ = optional(fs::remove_file(&old_path))?;
        }
        Ok(true)
    }

    fn destroy(&self, id: &str) -> io::Result<()> {
        let path = self.path(id)?;
        let Some(_guard) = self.lock(false)? else {
            return Ok(());
        };
        reject_symlink(&path)?;
        optional(fs::remove_file(path)).map(|_| ())
    }

    fn destroy_where(&self, predicate: &(dyn Fn(&str, &[u8]) -> bool + Sync)) -> io::Result<usize> {
        let Some(_guard) = self.lock(false)? else {
            return Ok(0);
        };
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
        let Some(_guard) = self.lock(false)? else {
            return Ok(0);
        };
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

// Store roots are trusted and writable only by the app; reject symlinks at every
// component created underneath the store root as well as final target paths.
fn reject_symlink(path: &Path) -> io::Result<()> {
    if optional(fs::symlink_metadata(path))?.is_some_and(|meta| meta.is_symlink()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symbolic link",
        ));
    }
    Ok(())
}

fn reject_symlinks_under(root: &Path, path: &Path) -> io::Result<()> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path outside store root"))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        current.push(component);
        reject_symlink(&current)?;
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
    fn independent_file_cache_instances_race_expired_add_with_single_winner() -> io::Result<()> {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir()?;
        let root = dir.path().to_path_buf();

        // Repeatedly seed an expired entry and race 12 independent `FileCache` instances
        // (each with its own in-process Mutex, relying on the OS file lock for mutual exclusion).
        for round in 0..8 {
            let key = format!("replay:expired-race-{round}");
            let seeder = FileCache::new(&root);
            let path = seeder.path(&key);
            let parent = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
            fs::create_dir_all(parent)?;
            fs::write(&path, b"0000000001expired")?;

            let workers = 12usize;
            let barrier = Arc::new(Barrier::new(workers));
            let handles: Vec<_> = (0..workers)
                .map(|worker_idx| {
                    let root = root.clone();
                    let key = key.clone();
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        // Separate `FileCache` instance per thread: Mutex is NOT shared;
                        // only the OS advisory file lock serializes expired-entry replacement.
                        let cache = FileCache::new(root);
                        let payload = format!("winner-{worker_idx}");
                        barrier.wait();
                        cache.add(&key, payload.as_bytes(), Duration::from_secs(600))
                    })
                })
                .collect();

            let mut wins = 0usize;
            for handle in handles {
                if handle.join().map_err(|_| io::Error::other("thread panic"))?? {
                    wins += 1;
                }
            }
            assert_eq!(
                wins, 1,
                "round {round}: strictly one independent instance must win expired-key add()"
            );
            assert!(
                seeder.get(&key)?.is_some(),
                "round {round}: winning entry must remain live"
            );

            // No temporary files may remain in the shard directory.
            let leftovers = fs::read_dir(parent)?
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
                .count();
            assert_eq!(leftovers, 0, "round {round}: temporary file leaked");
        }

        // Verify the OS lock genuinely blocks concurrent open file descriptions without
        // leaving extra dotfiles in the cache root.
        let held = FileCache::new(&root);
        let guard = held
            .lock(true)?
            .ok_or_else(|| io::Error::other("expected lock guard"))?;
        #[cfg(unix)]
        let probe = File::open(&root)?;
        #[cfg(not(unix))]
        let probe = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(CACHE_LOCK_FILE))?;
        assert!(
            matches!(probe.try_lock(), Err(fs::TryLockError::WouldBlock)),
            "OS directory/file lock must exclude independent open file descriptions"
        );
        drop(guard);
        probe
            .try_lock()
            .map_err(|err| io::Error::other(err.to_string()))?;
        #[cfg(unix)]
        {
            let hidden = fs::read_dir(&root)?
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
                .count();
            assert_eq!(
                hidden, 0,
                "directory lock must not create hidden files in cache root"
            );
        }
        Ok(())
    }

    #[test]
    fn prune_expired_reclaims_abandoned_entries_without_touching_live_replay_markers() -> io::Result<()> {
        // FileCache: expired saml2_acs entries removed, live saml2_replay & forever entries survive.
        let dir = tempfile::tempdir()?;
        let file = FileCache::new(dir.path());
        file.add(
            "saml2_replay:https://idp.example:_assert1",
            b"1999999999",
            Duration::from_secs(600),
        )?;
        file.forever("forever:key", b"stay")?;

        let expired_key = "saml2_acs:0123456789abcdef";
        let exp_path = file.path(expired_key);
        let exp_parent = exp_path.parent().ok_or_else(|| io::Error::other("no parent"))?;
        fs::create_dir_all(exp_parent)?;
        fs::write(&exp_path, b"0000000001abandoned-acs")?;
        assert!(exp_path.exists());

        assert_eq!(file.prune_expired()?, 1);
        assert!(!exp_path.exists(), "expired ACS file must be deleted from disk");
        assert_eq!(
            file.get("saml2_replay:https://idp.example:_assert1")?.as_deref(),
            Some(b"1999999999".as_slice())
        );
        assert_eq!(file.get("forever:key")?.as_deref(), Some(b"stay".as_slice()));
        assert_eq!(file.prune_expired()?, 0);

        // MemoryCache: expired entries removed, live replay markers & forever entries survive.
        let mem = MemoryCache::default();
        mem.add(
            "saml2_replay:https://idp.example:_assert2",
            b"live",
            Duration::from_secs(600),
        )?;
        mem.forever("forever:mem", b"stay")?;
        mem.put(
            "saml2_acs:fedcba9876543210",
            b"abandoned",
            Duration::from_millis(1),
        )?;
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(mem.prune_expired()?, 1);
        assert_eq!(
            mem.get("saml2_replay:https://idp.example:_assert2")?.as_deref(),
            Some(b"live".as_slice())
        );
        assert_eq!(mem.get("forever:mem")?.as_deref(), Some(b"stay".as_slice()));
        assert_eq!(mem.prune_expired()?, 0);
        Ok(())
    }

    #[test]
    fn file_sessions_rotate_refuses_predecessor_destroyed_by_invalidation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = FileSessions::new(dir.path(), Duration::from_secs(60));
        let old_id = "a".repeat(40);
        let new_id = "b".repeat(40);
        let survivor_id = "c".repeat(40);

        store.write(&old_id, b"victim-pending")?;
        store.write(&survivor_id, b"other-user")?;

        // Normal rotation of a live session succeeds and removes the predecessor.
        let rotated_id = "d".repeat(40);
        assert!(store.rotate(&survivor_id, &rotated_id, b"other-user-rotated")?);
        assert_eq!(store.read(&survivor_id)?, None);
        assert_eq!(
            store.read(&rotated_id)?.as_deref(),
            Some(b"other-user-rotated".as_slice())
        );

        // Admin invalidation deletes `old_id` before a concurrent rotation commits.
        assert_eq!(store.destroy_where(&|_id, bytes| bytes == b"victim-pending")?, 1);
        assert!(
            !store.rotate(&old_id, &new_id, b"victim-authenticated")?,
            "rotating an already-invalidated predecessor must return false"
        );
        assert_eq!(
            store.read(&new_id)?,
            None,
            "rejected rotated successor must never be persisted to disk"
        );
        assert!(!dir.path().join(&new_id).exists());
        // GC on an empty session directory leaves zero files (no lockfile clutter).
        let empty = tempfile::tempdir()?;
        let empty_store = FileSessions::new(empty.path(), Duration::from_secs(60));
        assert_eq!(empty_store.gc()?, 0);
        assert_eq!(fs::read_dir(empty.path())?.count(), 0);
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

    #[test]
    fn session_write_if_live_does_not_recreate_invalidated_or_expired_sessions() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let worker1 = FileSessions::new(dir.path(), Duration::from_secs(60));
        let worker2 = FileSessions::new(dir.path(), Duration::from_secs(60));
        let id = "e".repeat(40);

        // Missing session cannot be created via write_if_live.
        assert!(!worker1.write_if_live(&id, b"phantom")?);
        assert_eq!(worker1.read(&id)?, None);
        assert!(!dir.path().join(&id).exists());

        // Live session is updated atomically in place.
        worker1.write(&id, b"initial")?;
        assert!(worker1.write_if_live(&id, b"updated")?);
        assert_eq!(worker2.read(&id)?.as_deref(), Some(b"updated".as_slice()));

        // Worker 2 invalidates the session; worker 1's conditional save fails without recreating it.
        assert_eq!(worker2.destroy_where(&|sid, _| sid == id)?, 1);
        assert!(!worker1.write_if_live(&id, b"resurrected")?);
        assert_eq!(worker1.read(&id)?, None);
        assert!(!dir.path().join(&id).exists());

        // Expired session cannot be refreshed or resurrected by write_if_live.
        let expired_id = "f".repeat(40);
        worker1.write(&expired_id, b"old")?;
        let zero_ttl = FileSessions::new(dir.path(), Duration::ZERO);
        assert!(!zero_ttl.write_if_live(&expired_id, b"stale-update")?);
        assert_eq!(worker1.read(&expired_id)?.as_deref(), Some(b"old".as_slice()));
        Ok(())
    }

    #[test]
    fn file_cache_bounded_enforces_shared_limits_across_instances_and_restarts() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let worker1 = FileCache::new(dir.path());
        let worker2 = FileCache::new(dir.path());

        // Worker 1 fills the 2-entry budget; Worker 2 (fresh instance, zero shared memory)
        // immediately sees the shared budget exhausted.
        assert!(worker1.put_bounded(
            "saml2_acs",
            "saml2_acs:1",
            b"aaaa",
            Duration::from_secs(60),
            2,
            100
        )?);
        assert!(worker1.put_bounded(
            "saml2_acs",
            "saml2_acs:2",
            b"bbbb",
            Duration::from_secs(60),
            2,
            100
        )?);
        assert!(!worker2.put_bounded(
            "saml2_acs",
            "saml2_acs:3",
            b"cccc",
            Duration::from_secs(60),
            2,
            100
        )?);
        assert_eq!(worker2.get("saml2_acs:3")?, None);

        // Consuming one entry on Worker 2 frees its slot for Worker 1 immediately.
        assert_eq!(
            worker2.pull_bounded("saml2_acs", "saml2_acs:1")?.as_deref(),
            Some(b"aaaa".as_slice())
        );
        assert!(worker1.put_bounded(
            "saml2_acs",
            "saml2_acs:3",
            b"cccc",
            Duration::from_secs(60),
            2,
            100
        )?);

        // Byte budget is enforced across workers too (8 bytes live, max 10 -> 3 bytes rejected, 2 admitted?
        // count cap is 3 here so only bytes limit triggers).
        assert!(!worker2.put_bounded(
            "saml2_acs",
            "saml2_acs:4",
            b"ddd",
            Duration::from_secs(60),
            10,
            10
        )?);
        assert!(worker2.put_bounded("saml2_acs", "saml2_acs:4", b"dd", Duration::from_secs(60), 10, 10)?);

        // Consuming every remaining entry removes the bounded namespace directory too.
        assert!(worker1.pull_bounded("saml2_acs", "saml2_acs:2")?.is_some());
        assert!(worker1.pull_bounded("saml2_acs", "saml2_acs:3")?.is_some());
        assert!(worker1.pull_bounded("saml2_acs", "saml2_acs:4")?.is_some());
        assert!(!dir.path().join(BOUNDED_DIR).exists());

        // Strict isolation: pull_bounded never returns regular cache entries or other namespaces.
        worker1.add("saml2_replay:idp:_live", b"keep", Duration::from_secs(600))?;
        assert_eq!(worker1.pull_bounded("saml2_acs", "saml2_replay:idp:_live")?, None);
        assert!(worker1.put_bounded(
            "other_ns",
            "shared_key",
            b"other",
            Duration::from_secs(60),
            2,
            100
        )?);
        assert_eq!(worker1.pull_bounded("saml2_acs", "shared_key")?, None);
        assert_eq!(
            worker1.pull_bounded("other_ns", "shared_key")?.as_deref(),
            Some(b"other".as_slice())
        );

        // Rejected replacement MUST preserve the original entry in accounting and on disk.
        assert!(worker1.put_bounded("saml2_acs", "k1", b"aaaa", Duration::from_secs(60), 2, 8)?);
        assert!(worker1.put_bounded("saml2_acs", "k2", b"bbbb", Duration::from_secs(60), 2, 8)?);
        assert!(!worker2.put_bounded("saml2_acs", "k1", b"ccccc", Duration::from_secs(60), 2, 8)?);
        // k1 (4 bytes) + k2 (4 bytes) = 8 bytes still live, so a 3rd key or extra byte is rejected.
        assert!(!worker2.put_bounded("saml2_acs", "k3", b"x", Duration::from_secs(60), 3, 8)?);
        assert_eq!(
            worker2.pull_bounded("saml2_acs", "k1")?.as_deref(),
            Some(b"aaaa".as_slice())
        );
        assert_eq!(
            worker2.pull_bounded("saml2_acs", "k2")?.as_deref(),
            Some(b"bbbb".as_slice())
        );

        // Uppercase namespaces are rejected in both stores (case-insensitive filesystem safety).
        let Err(upper_err) = worker1.put_bounded("Saml2_Acs", "k", b"v", Duration::from_secs(60), 4, 100)
        else {
            return Err(io::Error::other("uppercase bounded namespace must be rejected"));
        };
        assert_eq!(upper_err.kind(), io::ErrorKind::InvalidInput);

        // Corrupt entry inside a bounded namespace fails closed on put_bounded, pull_bounded, and
        // prune_expired without deleting the corrupt file or touching live replay entries.
        assert!(worker1.put_bounded("saml2_acs", "good", b"ok", Duration::from_secs(60), 4, 100)?);
        let corrupt_path = worker1.bounded_path("saml2_acs", "corrupt")?;
        fs::write(&corrupt_path, b"short")?;
        let Err(corrupt_err) =
            worker2.put_bounded("saml2_acs", "next", b"v", Duration::from_secs(60), 4, 100)
        else {
            return Err(io::Error::other("corrupt bounded entry must fail closed on put"));
        };
        assert_eq!(corrupt_err.kind(), io::ErrorKind::InvalidData);
        let Err(pull_err) = worker2.pull_bounded("saml2_acs", "corrupt") else {
            return Err(io::Error::other("corrupt bounded entry must fail closed on pull"));
        };
        assert_eq!(pull_err.kind(), io::ErrorKind::InvalidData);
        assert!(
            corrupt_path.exists(),
            "corrupt bounded entry must not be silently deleted by pull_bounded"
        );
        let Err(prune_err) = worker2.prune_expired() else {
            return Err(io::Error::other(
                "corrupt bounded entry must fail closed on prune",
            ));
        };
        assert_eq!(prune_err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            worker1.get("saml2_replay:idp:_live")?.as_deref(),
            Some(b"keep".as_slice()),
            "bounded namespace errors must never touch unrelated live replay markers"
        );
        fs::remove_file(&corrupt_path)?;

        // Unexpected `.tmp*` file inside a bounded namespace fails closed without deletion.
        let stray_tmp = dir.path().join(BOUNDED_DIR).join("saml2_acs").join(".tmpstray");
        fs::write(&stray_tmp, b"stray")?;
        let Err(tmp_put_err) =
            worker2.put_bounded("saml2_acs", "next", b"v", Duration::from_secs(60), 4, 100)
        else {
            return Err(io::Error::other("unexpected .tmp file must fail closed on put"));
        };
        assert_eq!(tmp_put_err.kind(), io::ErrorKind::InvalidData);
        assert!(stray_tmp.exists());
        let Err(tmp_prune_err) = worker2.prune_expired() else {
            return Err(io::Error::other("unexpected .tmp file must fail closed on prune"));
        };
        assert_eq!(tmp_prune_err.kind(), io::ErrorKind::InvalidData);
        fs::remove_file(&stray_tmp)?;

        // Uppercase/mixed-case 40-hex filename inside a bounded namespace fails closed without deletion.
        let upper_hex = dir
            .path()
            .join(BOUNDED_DIR)
            .join("saml2_acs")
            .join("A".repeat(40));
        fs::write(&upper_hex, b"0000000001expired")?;
        let Err(upper_put_err) =
            worker2.put_bounded("saml2_acs", "next", b"v", Duration::from_secs(60), 4, 100)
        else {
            return Err(io::Error::other("uppercase hex file must fail closed on put"));
        };
        assert_eq!(upper_put_err.kind(), io::ErrorKind::InvalidData);
        assert!(upper_hex.exists());
        let Err(upper_prune_err) = worker2.prune_expired() else {
            return Err(io::Error::other("uppercase hex file must fail closed on prune"));
        };
        assert_eq!(upper_prune_err.kind(), io::ErrorKind::InvalidData);
        assert!(upper_hex.exists());
        fs::remove_file(&upper_hex)?;

        // Ancestor symlink under cache root is refused for put_bounded and prune_expired.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir()?;
            let link_dir = tempfile::tempdir()?;
            let link_cache = FileCache::new(link_dir.path());
            std::os::unix::fs::symlink(outside.path(), link_dir.path().join(BOUNDED_DIR))?;
            let Err(sym_err) =
                link_cache.put_bounded("saml2_acs", "k", b"v", Duration::from_secs(60), 4, 100)
            else {
                return Err(io::Error::other("symlinked _bounded ancestor must fail closed"));
            };
            assert_eq!(sym_err.kind(), io::ErrorKind::InvalidInput);
            let Err(prune_sym_err) = link_cache.prune_expired() else {
                return Err(io::Error::other(
                    "symlinked _bounded ancestor must fail closed on prune",
                ));
            };
            assert_eq!(prune_sym_err.kind(), io::ErrorKind::InvalidInput);
        }

        // Expired bounded entries are reclaimed by prune_expired() while live replay entries survive.
        let good_path = worker1.bounded_path("saml2_acs", "good")?;
        fs::write(&good_path, b"0000000001expired-handoff")?;
        assert_eq!(worker2.prune_expired()?, 1);
        assert!(!good_path.exists());
        assert_eq!(
            worker1.get("saml2_replay:idp:_live")?.as_deref(),
            Some(b"keep".as_slice())
        );

        // MemoryCache enforces the same namespace rules, isolation, caps, and rejected-replacement preservation.
        let mem = MemoryCache::default();
        let Err(mem_upper) = mem.put_bounded("Saml2_Acs", "k", b"v", Duration::from_secs(60), 2, 8) else {
            return Err(io::Error::other(
                "uppercase bounded namespace must be rejected in memory",
            ));
        };
        assert_eq!(mem_upper.kind(), io::ErrorKind::InvalidInput);
        mem.add("saml2_replay:idp:_mem", b"keep", Duration::from_secs(600))?;
        assert_eq!(mem.pull_bounded("saml2_acs", "saml2_replay:idp:_mem")?, None);
        assert!(mem.put_bounded("saml2_acs", "k1", b"1234", Duration::from_secs(60), 2, 8)?);
        assert!(!mem.put_bounded("saml2_acs", "k2", b"12345", Duration::from_secs(60), 2, 8)?);
        assert!(mem.put_bounded("saml2_acs", "k2", b"1234", Duration::from_secs(60), 2, 8)?);
        // Rejected replacement of k1 must keep k1 counted and intact.
        assert!(!mem.put_bounded("saml2_acs", "k1", b"12345", Duration::from_secs(60), 2, 8)?);
        assert!(!mem.put_bounded("saml2_acs", "k3", b"1", Duration::from_secs(60), 3, 8)?);
        assert_eq!(
            mem.pull_bounded("saml2_acs", "k1")?.as_deref(),
            Some(b"1234".as_slice())
        );
        assert!(mem.put_bounded("saml2_acs", "k3", b"1", Duration::from_secs(60), 2, 8)?);
        assert_eq!(
            mem.get("saml2_replay:idp:_mem")?.as_deref(),
            Some(b"keep".as_slice())
        );
        Ok(())
    }
}
