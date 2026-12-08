//! Builds the deterministic archive of read-only runtime assets.
#![forbid(unsafe_code)]

use flate2::{Compression, GzBuilder};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const PUBLIC_ROOT_FILES: &[&str] = &[
    "public/book_default_cover.png",
    "public/icon-128.png",
    "public/icon-180.png",
    "public/icon-32.png",
    "public/icon-64.png",
    "public/icon.ico",
    "public/icon.png",
    "public/loading.gif",
    "public/loading_error.png",
    "public/logo.png",
    "public/user_avatar.png",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let mut files = Vec::new();
    // Explicitly allowlist tracked asset subtrees so operator content under
    // `public/uploads/` is never embedded when the crate directory is used as a data dir.
    for entry in ["lang", "resources", "public/dist", "public/libs"]
        .into_iter()
        .chain(PUBLIC_ROOT_FILES.iter().copied())
    {
        collect(&root, entry, &mut files)?;
    }
    files.sort_unstable();
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let manifest = files.join("\n") + "\n";
    fs::write(out_dir.join("runtime-assets-manifest.txt"), manifest)?;
    let out = out_dir.join("runtime-assets.bin.gz");
    let mut archive = GzBuilder::new()
        .mtime(0)
        .operating_system(3)
        .write(fs::File::create(out)?, Compression::default());
    archive.write_all(b"OXASSETS\x01")?;
    archive.write_all(&u32::try_from(files.len())?.to_le_bytes())?;
    for relative in files {
        let bytes = fs::read(root.join(&relative))?;
        archive.write_all(&u16::try_from(relative.len())?.to_le_bytes())?;
        archive.write_all(relative.as_bytes())?;
        archive.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
        archive.write_all(&bytes)?;
    }
    archive.finish()?;
    Ok(())
}

fn collect(root: &Path, relative: &str, files: &mut Vec<String>) -> io::Result<()> {
    if relative == "public/uploads" || relative.starts_with("public/uploads/") {
        return Ok(());
    }
    let path = root.join(relative);
    println!("cargo:rerun-if-changed={relative}");
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_dir() {
        for entry in path.read_dir()? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "asset name is not UTF-8"))?;
            collect(root, &format!("{relative}/{name}"), files)?;
        }
    } else if kind.is_file() {
        files.push(relative.to_owned());
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("non-regular runtime asset: {relative}"),
        ));
    }
    Ok(())
}
