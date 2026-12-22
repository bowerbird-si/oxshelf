//! Bounded, handle-relative indexing of a local folder.
//!
//! ```no_run
//! let index = oxshelf_core::mirror::scan::scan(std::path::Path::new("manual"))?;
//! # Ok::<(), oxshelf_core::mirror::scan::ScanError>(())
//! ```

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Maximum entries visited, including skipped entries.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_ENTRIES, 50_000);
/// ```
pub const MAX_ENTRIES: usize = 50_000;

/// Maximum Markdown files.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_MARKDOWN_FILES, 10_000);
/// ```
pub const MAX_MARKDOWN_FILES: usize = 10_000;

/// Maximum bytes in a Markdown file.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_MARKDOWN_BYTES, 2 * 1024 * 1024);
/// ```
pub const MAX_MARKDOWN_BYTES: usize = 2 * 1024 * 1024;

/// Maximum Markdown bytes across the tree.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_TOTAL_MARKDOWN_BYTES, 256 * 1024 * 1024);
/// ```
pub const MAX_TOTAL_MARKDOWN_BYTES: usize = 256 * 1024 * 1024;

/// Maximum relative path length in bytes.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_PATH_BYTES, 1_024);
/// ```
pub const MAX_PATH_BYTES: usize = 1_024;

/// Maximum number of folder levels under the root.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_FOLDER_DEPTH, 17);
/// ```
pub const MAX_FOLDER_DEPTH: usize = 17;

/// Maximum bytes in a front matter block.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_FRONT_MATTER_BYTES, 64 * 1024);
/// ```
pub const MAX_FRONT_MATTER_BYTES: usize = 64 * 1024;

/// Maximum bytes of sanitized HTML per page.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_HTML_BYTES, 2 * 1024 * 1024);
/// ```
pub const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;

/// Maximum examples retained per report list.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::scan::MAX_REPORT_ITEMS, 10_000);
/// ```
pub const MAX_REPORT_ITEMS: usize = 10_000;

/// One regular Markdown file.
///
/// ```
/// use oxshelf_core::mirror::scan::MarkdownFile;
/// let file = MarkdownFile { bytes: vec![], hash: [0; 32] };
/// assert!(file.bytes.is_empty());
/// ```
#[derive(Debug)]
pub struct MarkdownFile {
    /// File contents.
    ///
    /// ```
    /// # fn example(file: &oxshelf_core::mirror::scan::MarkdownFile) {
    /// let size = file.bytes.len();
    /// # }
    /// ```
    pub bytes: Vec<u8>,
    /// SHA-256 digest of the bytes.
    ///
    /// ```
    /// # fn example(file: &oxshelf_core::mirror::scan::MarkdownFile) {
    /// let digest = hex::encode(file.hash);
    /// # }
    /// ```
    pub hash: [u8; 32],
}

/// A complete tree, keyed by slash-separated paths relative to its root.
///
/// ```
/// let index = oxshelf_core::mirror::scan::FolderIndex::default();
/// assert!(index.markdown.is_empty());
/// ```
#[derive(Debug, Default)]
pub struct FolderIndex {
    /// Markdown content by relative path.
    ///
    /// ```
    /// # let index = oxshelf_core::mirror::scan::FolderIndex::default();
    /// assert!(!index.markdown.contains_key("README.md"));
    /// ```
    pub markdown: BTreeMap<String, MarkdownFile>,
    /// Other regular files.
    ///
    /// ```
    /// # let index = oxshelf_core::mirror::scan::FolderIndex::default();
    /// assert!(index.files.is_empty());
    /// ```
    pub files: BTreeSet<String>,
    /// Directories below the root.
    ///
    /// ```
    /// # let index = oxshelf_core::mirror::scan::FolderIndex::default();
    /// assert!(index.folders.is_empty());
    /// ```
    pub folders: BTreeSet<String>,
    /// Skipped paths as raw slash-separated bytes, including names with invalid UTF-8.
    ///
    /// ```
    /// # let index = oxshelf_core::mirror::scan::FolderIndex::default();
    /// assert!(index.skipped.is_empty());
    /// ```
    pub skipped: BTreeMap<Vec<u8>, SkipReason>,
}

pub(super) fn display_path(path: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(path) {
        Ok(path) => Cow::Borrowed(path),
        Err(_) => Cow::Owned(
            path.split(|&byte| byte == b'/')
                .map(|segment| {
                    std::str::from_utf8(segment).map_or_else(
                        |_| {
                            percent_encoding::percent_encode(segment, percent_encoding::NON_ALPHANUMERIC)
                                .to_string()
                        },
                        str::to_owned,
                    )
                })
                .collect::<Vec<_>>()
                .join("/"),
        ),
    }
}

/// Why the walk ignored an entry.
///
/// ```
/// use oxshelf_core::mirror::scan::SkipReason;
/// assert_ne!(SkipReason::Hidden, SkipReason::SymbolicLink);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SkipReason {
    /// Symbolic link.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::SkipReason::SymbolicLink;
    /// ```
    SymbolicLink,
    /// Name starts with a dot.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::SkipReason::Hidden;
    /// ```
    Hidden,
    /// Invalid UTF-8 name.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::SkipReason::NotUtf8;
    /// ```
    NotUtf8,
    /// Markdown page exceeded the HTML sanitizer limits and was skipped via `--skip-oversized`.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::SkipReason::Oversized;
    /// ```
    Oversized,
}

/// Why the walk could not return a complete index.
///
/// ```
/// use oxshelf_core::mirror::scan::ScanError;
/// assert!(ScanError::UnsupportedPlatform.to_string().contains("Unix"));
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScanError {
    /// This platform lacks the required Unix directory handles.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::ScanError::UnsupportedPlatform;
    /// ```
    #[error("the Markdown folder mirror requires Unix")]
    UnsupportedPlatform,
    /// The path could not be inspected or read safely.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::ScanError::Io("README.md".into(), std::io::ErrorKind::NotFound.into());
    /// ```
    #[error("{0}: {1}")]
    Io(String, #[source] std::io::Error),
    /// The entry's type changed between discovery and opening.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::scan::ScanError::ChangedType("guide".into());
    /// ~~~
    #[error("{0}: entry changed type during scan")]
    ChangedType(String),
    /// A named walk limit was exceeded at a path.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::scan::ScanError::Limit("README.md".into(), "file bytes");
    /// ```
    #[error("{0}: exceeded mirror limit for {1}")]
    Limit(String, &'static str),
}

/// Indexes a local Markdown folder, failing on any incomplete walk.
///
/// ```no_run
/// let index = oxshelf_core::mirror::scan::scan(std::path::Path::new("manual"))?;
/// # Ok::<(), oxshelf_core::mirror::scan::ScanError>(())
/// ```
pub fn scan(root: &Path) -> Result<FolderIndex, ScanError> {
    #[cfg(unix)]
    return unix::walk(
        root,
        Limits {
            entries: MAX_ENTRIES,
            files: MAX_MARKDOWN_FILES,
            bytes: MAX_MARKDOWN_BYTES,
            total: MAX_TOTAL_MARKDOWN_BYTES,
            path: MAX_PATH_BYTES,
            depth: MAX_FOLDER_DEPTH,
        },
    );
    #[cfg(not(unix))]
    {
        let _ = root;
        Err(ScanError::UnsupportedPlatform)
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct Limits {
    entries: usize,
    files: usize,
    bytes: usize,
    total: usize,
    path: usize,
    depth: usize,
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::{
        fd::OwnedFd,
        fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
    };
    use std::{io::Read, path::Component};

    const OPEN: OFlags = OFlags::RDONLY.union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW);
    const DIRECTORY: OFlags = OPEN.union(OFlags::DIRECTORY);

    fn io(path: &str, error: impl Into<std::io::Error>) -> ScanError {
        ScanError::Io(path.into(), error.into())
    }

    fn opened(path: &str, error: rustix::io::Errno) -> ScanError {
        match error {
            rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP => ScanError::ChangedType(path.into()),
            _ => io(path, error),
        }
    }

    fn verify(fd: &OwnedFd, path: &str, expected: FileType) -> Result<(), ScanError> {
        let stat = fs::fstat(fd).map_err(|error| io(path, error))?;
        if FileType::from_raw_mode(stat.st_mode) != expected {
            return Err(ScanError::ChangedType(path.into()));
        }
        Ok(())
    }

    pub(super) fn walk(root: &Path, limits: Limits) -> Result<FolderIndex, ScanError> {
        let label = root.to_string_lossy();
        let start = if root.is_absolute() { "/" } else { "." };
        let mut fd = fs::open(start, DIRECTORY, Mode::empty()).map_err(|error| io(&label, error))?;
        verify(&fd, &label, FileType::Directory)?;
        for part in root.components() {
            if matches!(part, Component::RootDir | Component::CurDir) {
                continue;
            }
            fd = fs::openat(&fd, part.as_os_str(), DIRECTORY, Mode::empty())
                .map_err(|error| io(&label, error))?;
            verify(&fd, &label, FileType::Directory)?;
        }
        let mut walker = Walker {
            limits,
            entries: 0,
            total: 0,
            index: FolderIndex::default(),
        };
        walker.visit(&fd, "", 0)?;
        Ok(walker.index)
    }

    struct Walker {
        limits: Limits,
        entries: usize,
        total: usize,
        index: FolderIndex,
    }

    impl Walker {
        fn visit(&mut self, fd: &OwnedFd, parent: &str, depth: usize) -> Result<(), ScanError> {
            for item in Dir::read_from(fd).map_err(|error| io(parent, error))? {
                let item = item.map_err(|error| io(parent, error))?;
                let name = item.file_name().to_bytes();
                if matches!(name, b"." | b"..") {
                    continue;
                }
                let mut relative = parent.as_bytes().to_vec();
                if !relative.is_empty() {
                    relative.push(b'/');
                }
                relative.extend_from_slice(name);
                self.entries += 1;
                if self.entries > self.limits.entries {
                    return Err(ScanError::Limit(
                        display_path(&relative).into_owned(),
                        "directory entries",
                    ));
                }
                if relative.len() > self.limits.path {
                    return Err(ScanError::Limit(
                        display_path(&relative).into_owned(),
                        "relative path bytes",
                    ));
                }
                if name.starts_with(b".") {
                    self.index.skipped.insert(relative, SkipReason::Hidden);
                    continue;
                }
                let Ok(name) = std::str::from_utf8(name) else {
                    self.index.skipped.insert(relative, SkipReason::NotUtf8);
                    continue;
                };
                let path = display_path(&relative);
                let stat =
                    fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|error| io(&path, error))?;
                let kind = FileType::from_raw_mode(stat.st_mode);
                match kind {
                    FileType::Symlink => {
                        self.index.skipped.insert(relative, SkipReason::SymbolicLink);
                    }
                    FileType::Directory => {
                        if depth >= self.limits.depth {
                            return Err(ScanError::Limit(path.into_owned(), "folder depth"));
                        }
                        let child = fs::openat(fd, name, DIRECTORY, Mode::empty())
                            .map_err(|error| opened(&path, error))?;
                        verify(&child, &path, kind)?;
                        self.visit(&child, &path, depth + 1)?;
                        self.index.folders.insert(path.into_owned());
                    }
                    FileType::RegularFile => self.file(fd, name, path.into_owned())?,
                    _ => return Err(io(&path, std::io::Error::other("unsupported entry type"))),
                }
            }
            Ok(())
        }

        fn file(&mut self, parent: &OwnedFd, name: &str, path: String) -> Result<(), ScanError> {
            // NONBLOCK avoids hanging if a regular file is swapped for a FIFO between calls.
            let fd = fs::openat(parent, name, OPEN | OFlags::NONBLOCK, Mode::empty())
                .map_err(|error| opened(&path, error))?;
            verify(&fd, &path, FileType::RegularFile)?;
            if !name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("md"))
            {
                self.index.files.insert(path);
                return Ok(());
            }
            if self.index.markdown.len() >= self.limits.files {
                return Err(ScanError::Limit(path, "Markdown file count"));
            }
            let remaining = self.limits.total - self.total;
            let ceiling = remaining.min(self.limits.bytes);
            let mut bytes = Vec::new();
            std::fs::File::from(fd)
                .take((ceiling + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|error| io(&path, error))?;
            if bytes.len() > ceiling {
                let limit = if remaining < self.limits.bytes {
                    "total Markdown bytes"
                } else {
                    "Markdown file bytes"
                };
                return Err(ScanError::Limit(path, limit));
            }
            self.total += bytes.len();
            use sha2::{Digest, Sha256};
            let hash = Sha256::digest(&bytes).into();
            self.index.markdown.insert(path, MarkdownFile { bytes, hash });
            Ok(())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    #[test]
    fn only_reads_regular_markdown_with_no_link_components() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("child")).unwrap();
        fs::write(root.path().join("child/Read.MD"), b"hello").unwrap();
        fs::write(root.path().join("plain.txt"), b"other").unwrap();
        fs::write(root.path().join(".hidden.md"), b"hidden").unwrap();
        fs::write(
            root.path().join(std::ffi::OsStr::from_bytes(b"bad\xff.md")),
            b"bad",
        )
        .unwrap();
        fs::write(outside.path().join("secret.md"), b"outside").unwrap();
        symlink("child/Read.MD", root.path().join("inside.md")).unwrap();
        symlink(outside.path().join("secret.md"), root.path().join("outside.md")).unwrap();
        symlink(outside.path(), root.path().join("outside-dir")).unwrap();

        let index = scan(root.path()).unwrap();
        assert_eq!(index.markdown["child/Read.MD"].bytes, b"hello");
        assert_eq!(
            hex::encode(index.markdown["child/Read.MD"].hash),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(index.markdown.len(), 1);
        assert!(index.files.contains("plain.txt"));
        assert!(index.folders.contains("child"));
        assert_eq!(index.skipped.len(), 5);
        assert_eq!(index.skipped[b"outside-dir".as_slice()], SkipReason::SymbolicLink);
        assert_eq!(index.skipped[b".hidden.md".as_slice()], SkipReason::Hidden);
        assert!(
            index
                .skipped
                .values()
                .any(|reason| *reason == SkipReason::NotUtf8)
        );
        fs::create_dir(outside.path().join("real")).unwrap();
        assert!(matches!(
            scan(&root.path().join("outside-dir/real")),
            Err(ScanError::Io(..))
        ));
    }

    #[test]
    fn rejects_every_over_limit_listing() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("child")).unwrap();
        fs::write(root.path().join("child/a.md"), b"hello").unwrap();
        let limits = Limits {
            entries: 2,
            files: 1,
            bytes: 5,
            total: 5,
            path: 10,
            depth: 1,
        };
        assert!(unix::walk(root.path(), limits).is_ok());
        for limited in [
            Limits { entries: 1, ..limits },
            Limits { files: 0, ..limits },
            Limits { bytes: 4, ..limits },
            Limits { total: 4, ..limits },
            Limits { path: 9, ..limits },
            Limits { depth: 0, ..limits },
        ] {
            assert!(matches!(
                unix::walk(root.path(), limited),
                Err(ScanError::Limit(..))
            ));
        }
    }
}
