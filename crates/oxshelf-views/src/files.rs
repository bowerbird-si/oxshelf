use std::{fs::File, io, path::Path};

/// An opened public file and the MIME type for its response.
///
/// ```no_run
/// # fn example() -> std::io::Result<()> {
/// let asset = oxshelf_views::resolve_public_asset("public", "dist/app.js")?;
/// assert_eq!(asset.content_type, "text/javascript; charset=utf-8");
/// # Ok(())
/// # }
/// ```
pub struct PublicAsset {
    /// File handle for streaming the response.
    ///
    /// ```no_run
    /// # fn example() -> std::io::Result<()> {
    /// let asset = oxshelf_views::resolve_public_asset("public", "icon.png")?;
    /// assert!(asset.file.metadata()?.is_file());
    /// # Ok(())
    /// # }
    /// ```
    pub file: File,
    /// MIME type including a charset for textual assets.
    ///
    /// ```no_run
    /// # fn example() -> std::io::Result<()> {
    /// assert_eq!(oxshelf_views::resolve_public_asset("public", "icon.png")?.content_type, "image/png");
    /// # Ok(())
    /// # }
    /// ```
    pub content_type: &'static str,
}

pub(crate) fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid deployment path")
}

pub(crate) fn safe_parts(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    })
}

// Use descriptor-relative opens on Unix so a symlink swap cannot escape the tree.
#[cfg(unix)]
fn directory_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(unix)]
pub(crate) fn confined_dir(root: &Path) -> io::Result<File> {
    use rustix::fs::{CWD, Mode, openat};
    use std::{ffi::OsStr, path::Component};

    if root.as_os_str().is_empty() {
        return Err(invalid_path());
    }
    let dir_flags = directory_flags();
    let mut directory = openat(
        CWD,
        if root.is_absolute() { "/" } else { "." },
        dir_flags,
        Mode::empty(),
    )?;
    for component in root.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::ParentDir => OsStr::new(".."),
            Component::RootDir | Component::CurDir => continue,
            Component::Prefix(_) => return Err(invalid_path()),
        };
        directory = openat(&directory, name, dir_flags, Mode::empty())?;
    }
    Ok(File::from(directory))
}

#[cfg(unix)]
pub(crate) fn confined_file(root: &Path, relative: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};

    if !safe_parts(relative) {
        return Err(invalid_path());
    }
    let mut directory = confined_dir(root)?;
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            let fd = openat(
                &directory,
                part,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let file = File::from(fd);
            return file
                .metadata()?
                .is_file()
                .then_some(file)
                .ok_or_else(invalid_path);
        }
        directory = File::from(openat(&directory, part, directory_flags(), Mode::empty())?);
    }
    Err(invalid_path())
}

// Metadata checks and path-based opens are separate on non-Unix. The deployment
// tree must be application-owned and read-only to untrusted users.
#[cfg(not(unix))]
pub(crate) fn confined_file(root: &Path, relative: &str) -> io::Result<File> {
    use std::fs;

    if !safe_parts(relative) || !fs::symlink_metadata(root)?.is_dir() {
        return Err(invalid_path());
    }
    let mut path = root.to_path_buf();
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path)?;
        if (parts.peek().is_some() && !metadata.is_dir()) || (parts.peek().is_none() && !metadata.is_file()) {
            return Err(invalid_path());
        }
    }
    File::open(path)
}

/// Opens a known public asset from an operator-managed, read-only deployment tree.
/// Paths are unescaped and relative to the public root. Symlinks within the tree
/// (including its root), unknown extensions and ambiguous paths are rejected.
/// Unix enforces this with descriptor-relative `O_NOFOLLOW` opens. Other platforms
/// use metadata checks followed by a path-based open and rely on the application-owned
/// tree remaining read-only to untrusted users between the check and open.
///
/// ```
/// assert!(oxshelf_views::resolve_public_asset("public", "../secret.js").is_err());
/// ```
pub fn resolve_public_asset(public_root: impl AsRef<Path>, rel_path: &str) -> io::Result<PublicAsset> {
    if !rel_path.is_ascii() {
        return Err(invalid_path());
    }
    let content_type = match Path::new(rel_path).extension().and_then(|ext| ext.to_str()) {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("ico") => "image/vnd.microsoft.icon",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        Some("woff") if rel_path.starts_with("libs/tinymce/") => "font/woff",
        Some("json") if rel_path.starts_with("libs/tinymce/") => "application/json",
        Some("txt" | "md" | "ts") if rel_path.starts_with("libs/tinymce/") => "text/plain; charset=utf-8",
        Some("map") => "application/json",
        _ => return Err(invalid_path()),
    };
    Ok(PublicAsset {
        file: confined_file(public_root.as_ref(), rel_path)?,
        content_type,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn tinymce_rejects_directory_and_leaf_symlinks() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("script.js"), "not public")?;
        let tinymce = root.path().join("libs/tinymce");
        fs::create_dir_all(&tinymce)?;
        symlink(outside.path(), tinymce.join("plugins"))?;
        symlink(outside.path().join("script.js"), tinymce.join("tinymce.min.js"))?;
        for path in ["libs/tinymce/plugins/script.js", "libs/tinymce/tinymce.min.js"] {
            assert!(resolve_public_asset(root.path(), path).is_err());
        }
        Ok(())
    }
}
