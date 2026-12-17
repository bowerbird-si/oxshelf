use flate2::bufread::GzDecoder;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::{Builder, TempDir};

const BUNDLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime-assets.bin.gz"));
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime-assets-manifest.txt"));
const MAGIC: &[u8; 9] = b"OXASSETS\x01";
const MAX_ENTRIES: u32 = 4096;
const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Shared handle to the read-only assets used by an OxShelf deployment.
///
/// ```
/// let data = tempfile::tempdir()?;
/// let assets = oxshelf::RuntimeAssets::resolve(data.path())?;
/// assert!(assets.root().join("public/dist/app/manifest.json").is_file());
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct RuntimeAssets {
    root: PathBuf,
    _staging: Option<TempDir>,
}

impl RuntimeAssets {
    /// Uses a complete on-disk asset tree, or stages the embedded assets until the last handle drops.
    pub fn resolve(data_root: &Path) -> io::Result<Arc<Self>> {
        if MANIFEST
            .lines()
            .filter(|path| !path.is_empty())
            .all(|path| data_root.join(path).is_file())
        {
            return Ok(Arc::new(Self {
                root: data_root.to_owned(),
                _staging: None,
            }));
        }
        let mut builder = Builder::new();
        builder.prefix("oxshelf-assets-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let staging = builder.tempdir()?;
        extract(BUNDLE, staging.path())?;
        Ok(Arc::new(Self {
            root: staging.path().to_owned(),
            _staging: Some(staging),
        }))
    }

    /// Returns the directory containing the asset trees.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn read<const N: usize>(source: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn extract(bundle: &[u8], root: &Path) -> io::Result<()> {
    let mut archive = GzDecoder::new(bundle);
    if &read::<9>(&mut archive)? != MAGIC {
        return Err(invalid("invalid runtime asset archive header"));
    }
    let count = u32::from_le_bytes(read(&mut archive)?);
    if count > MAX_ENTRIES {
        return Err(invalid("too many runtime assets"));
    }
    let mut bytes_left = MAX_BYTES;
    for _ in 0..count {
        let mut path = vec![0; usize::from(u16::from_le_bytes(read(&mut archive)?))];
        archive.read_exact(&mut path)?;
        let path = std::str::from_utf8(&path).map_err(|_| invalid("invalid runtime asset path encoding"))?;
        if !["lang/", "resources/", "public/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
            || path.starts_with("public/uploads/")
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || path.contains(['\\', '\0', ':'])
        {
            return Err(invalid("invalid runtime asset path"));
        }
        let size = u64::from(u32::from_le_bytes(read(&mut archive)?));
        bytes_left = bytes_left
            .checked_sub(size)
            .ok_or_else(|| invalid("runtime assets exceed size limit"))?;
        let path = root.join(path);
        fs::create_dir_all(
            path.parent()
                .ok_or_else(|| invalid("runtime asset has no parent"))?,
        )?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        if io::copy(&mut archive.by_ref().take(size), &mut file)? != size {
            return Err(invalid("truncated runtime asset"));
        }
    }
    // Reading through EOF verifies the gzip checksum. Reject extra data both
    // inside the gzip stream and after its single member.
    if archive.read(&mut [0])? != 0 || !archive.into_inner().is_empty() {
        return Err(invalid("trailing data in runtime asset archive"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn archive(entries: &[(&[u8], &[u8])], suffix: &[u8]) -> io::Result<Vec<u8>> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(MAGIC)?;
        gz.write_all(&(entries.len() as u32).to_le_bytes())?;
        for (path, contents) in entries {
            gz.write_all(&(path.len() as u16).to_le_bytes())?;
            gz.write_all(path)?;
            gz.write_all(&(contents.len() as u32).to_le_bytes())?;
            gz.write_all(contents)?;
        }
        gz.write_all(suffix)?;
        gz.finish()
    }

    #[test]
    fn rejects_corruption_traversal_and_excess_entries() -> io::Result<()> {
        for bad in [
            &b"public/../../outside"[..],
            b"/public/file",
            b"lang/./file",
            b"resources/a//file",
            b"public/dir\\file",
            b"public/file\0",
            b"public/\xff",
            b"public/uploads/secret.txt",
            b"other/file",
        ] {
            let target = tempfile::tempdir()?;
            assert!(extract(&archive(&[(bad, b"contents")], b"")?, target.path()).is_err());
            assert_eq!(target.path().read_dir()?.count(), 0);
        }
        let count_or_size = |count: u32, length: u32| -> io::Result<Vec<u8>> {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(MAGIC)?;
            gz.write_all(&count.to_le_bytes())?;
            gz.write_all(&6u16.to_le_bytes())?;
            gz.write_all(b"lang/x")?;
            gz.write_all(&length.to_le_bytes())?;
            gz.finish()
        };
        let mut trailing_member = archive(&[], b"")?;
        trailing_member.extend(archive(&[], b"")?);
        for bad in [
            b"not-gzip".to_vec(),
            archive(&[(b"lang/x", b"one"), (b"lang/x", b"two")], b"")?,
            archive(&[], b"trailing")?,
            trailing_member,
            count_or_size(MAX_ENTRIES + 1, 0)?,
            count_or_size(1, MAX_BYTES as u32 + 1)?,
            count_or_size(1, 1)?,
        ] {
            assert!(extract(&bad, tempfile::tempdir()?.path()).is_err());
        }
        Ok(())
    }

    #[test]
    fn embedded_tree_lives_until_last_handle_drops() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let assets = RuntimeAssets::resolve(data.path())?;
        let staging = assets.root().to_owned();
        let other_owner = assets.clone();
        drop(assets);
        assert!(staging.exists());
        drop(other_owner);
        assert!(!staging.exists());
        Ok(())
    }

    #[test]
    fn incomplete_disk_tree_falls_back_to_embedded_bundle() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for rel in MANIFEST.lines().filter(|path| !path.is_empty()) {
            if rel == "resources/views/auth/login.blade.html" {
                continue;
            }
            let dest = data.path().join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(crate_root.join(rel), &dest)?;
        }
        // Missing even a single bundled view must fall back to the embedded assets.
        let assets = RuntimeAssets::resolve(data.path())?;
        assert_ne!(assets.root(), data.path());
        assert!(
            assets
                .root()
                .join("resources/views/auth/login.blade.html")
                .is_file()
        );
        assert!(!assets.root().join("public/uploads").exists());
        Ok(())
    }

    #[test]
    fn complete_disk_tree_is_used_without_extraction() -> io::Result<()> {
        let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let assets = RuntimeAssets::resolve(crate_root)?;
        assert_eq!(assets.root(), crate_root);
        let override_dir = tempfile::tempdir()?;
        for rel in MANIFEST.lines().filter(|path| !path.is_empty()) {
            let dest = override_dir.path().join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(crate_root.join(rel), &dest)?;
        }
        let override_assets = RuntimeAssets::resolve(override_dir.path())?;
        assert_eq!(override_assets.root(), override_dir.path());
        drop(override_assets);
        assert!(override_dir.path().exists());
        Ok(())
    }
}
