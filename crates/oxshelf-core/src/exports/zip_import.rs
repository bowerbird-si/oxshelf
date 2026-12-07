use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Cursor, Read, Seek},
    path::PathBuf,
};

use serde_json::Value;
use zip::ZipArchive;

use super::ZipExportEnvelope;

/// Portable ZIP validation failures keyed by the affected model field or archive section.
///
/// ```
/// use oxshelf_core::exports::ZipValidationErrors;
/// let errors = ZipValidationErrors::default();
/// assert!(errors.0.is_empty());
/// ```
#[derive(Debug, Default, thiserror::Error)]
#[error("The portable ZIP could not be validated")]
pub struct ZipValidationErrors(pub BTreeMap<String, ZipValidationIssue>);

/// A localized ZIP validation rule with values for its catalog placeholders.
///
/// ```
/// use oxshelf_core::exports::ZipValidationIssue;
/// let issue = ZipValidationIssue { rule: "validation.required", values: vec![] };
/// assert_eq!(issue.rule, "validation.required");
/// ```
#[derive(Debug)]
pub struct ZipValidationIssue {
    /// Translation catalog key.
    pub rule: &'static str,
    /// Values specific to this failure.
    pub values: Vec<(&'static str, String)>,
}

/// Validated BookStack data and privately spooled file members. Files are stored
/// under generated names, never under ZIP entry paths.
///
/// ```
/// use oxshelf_core::exports::ZipExportReader;
/// assert!(ZipExportReader::validate(b"not a zip", 1_000_000).is_err());
/// ```
#[derive(Debug)]
pub struct ZipExportReader {
    /// The decoded archive model.
    pub data: ZipExportEnvelope,
    files: HashMap<String, Member>,
    _spool: tempfile::TempDir,
}

#[derive(Debug)]
struct Member {
    path: PathBuf,
    len: u64,
    image_extension: Option<&'static str>,
    mime: &'static str,
}

impl ZipExportReader {
    /// Validates structure, size, metadata and referenced files using confined temporary spooling.
    pub fn validate(bytes: &[u8], upload_limit: u64) -> Result<Self, ZipValidationErrors> {
        Self::validate_reader(Cursor::new(bytes), bytes.len() as u64, upload_limit)
    }

    pub(super) fn validate_reader(
        reader: impl Read + Seek,
        len: u64,
        upload_limit: u64,
    ) -> Result<Self, ZipValidationErrors> {
        const MAX_ENTRIES: usize = 4096;
        let entry_limit = upload_limit;
        let total_limit = upload_limit.saturating_mul(5);
        if len > entry_limit {
            return Err(error("format", "validation.zip_file_size"));
        }
        let format = |_: zip::result::ZipError| error("format", "errors.import_zip_cant_read");
        let mut zip = ZipArchive::new(reader).map_err(format)?;
        if zip.len() > MAX_ENTRIES || zip.has_duplicate_names() {
            return Err(error("format", "errors.import_zip_cant_read"));
        }
        let mut declared_total = 0u64;
        for index in 0..zip.len() {
            let item = zip.by_index_raw(index).map_err(format)?;
            let name = item.name().map_err(format)?;
            if !safe_path(name.strip_suffix('/').unwrap_or(&name))
                || item.enclosed_name().is_none()
                || item.encrypted()
                || item.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000)
            {
                return Err(error("format", "errors.import_zip_cant_read"));
            }
            if item.size() > entry_limit {
                return Err(error("format", "validation.zip_file_size"));
            }
            declared_total = declared_total.saturating_add(item.size());
            if declared_total > total_limit {
                return Err(error("files", "validation.zip_files_total_size"));
            }
        }

        let io = |_: std::io::Error| error("format", "errors.import_zip_cant_read");
        let spool = tempfile::tempdir().map_err(io)?;
        let mut data = None;
        let mut files = HashMap::new();
        let mut total = 0u64;
        for index in 0..zip.len() {
            let item = zip.by_index(index).map_err(format)?;
            let name = item.name().map_err(format)?.into_owned();
            let declared = item.size();
            let retain = name == "data.json" || (name.starts_with("files/") && !item.is_dir());
            let mut reader = item.take(declared.saturating_add(1));
            let read = if retain {
                let path = spool.path().join(index.to_string());
                let mut file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(io)?;
                let read = std::io::copy(&mut reader, &mut file).map_err(io)?;
                if name == "data.json" {
                    data = Some(path);
                } else {
                    file.rewind().map_err(io)?;
                    let mut header = [0; 64];
                    let count = file.read(&mut header).map_err(io)?;
                    files.insert(
                        name,
                        Member {
                            path,
                            len: read,
                            image_extension: image_extension(&header[..count]),
                            mime: infer::get(&header[..count])
                                .map_or("application/octet-stream", |kind| kind.mime_type()),
                        },
                    );
                }
                read
            } else {
                std::io::copy(&mut reader, &mut std::io::sink()).map_err(io)?
            };
            if read != declared {
                return Err(error("format", "errors.import_zip_cant_read"));
            }
            total = total.saturating_add(read);
            if total > total_limit {
                return Err(error("files", "validation.zip_files_total_size"));
            }
        }
        let data = data.ok_or_else(|| error("format", "errors.import_zip_cant_decode_data"))?;
        let open = || {
            std::fs::File::open(&data)
                .map(std::io::BufReader::new)
                .map_err(io)
        };
        let root: Value = serde_json::from_reader(open()?)
            .map_err(|_| error("format", "errors.import_zip_cant_decode_data"))?;
        let present: Vec<_> = ["book", "chapter", "page"]
            .into_iter()
            .filter(|kind| root.get(kind).is_some_and(|value| !value.is_null()))
            .collect();
        let [kind] = present.as_slice() else {
            return Err(error("format", "errors.import_zip_no_data"));
        };
        let mut validator = Validator {
            files: &files,
            ids: HashSet::new(),
            total: 0,
            errors: ZipValidationErrors::default(),
        };
        validator.model(kind, kind, &root[kind]);
        if validator.total > total_limit {
            validator.fail("files", "validation.zip_files_total_size");
        }
        if !validator.errors.0.is_empty() {
            return Err(validator.errors);
        }
        let data = serde_json::from_reader(open()?)
            .map_err(|_| error("format", "errors.import_zip_cant_decode_data"))?;
        Ok(Self {
            data,
            files,
            _spool: spool,
        })
    }

    /// Gets the bytes for a relative portable file reference.
    pub async fn file(&self, reference: &str) -> Option<Vec<u8>> {
        tokio::fs::read(&self.files.get(&format!("files/{reference}"))?.path)
            .await
            .ok()
    }
}

pub(super) fn error(key: &str, rule: &'static str) -> ZipValidationErrors {
    ZipValidationErrors(BTreeMap::from([(
        key.to_owned(),
        ZipValidationIssue { rule, values: vec![] },
    )]))
}

fn safe_path(name: &str) -> bool {
    !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

struct Validator<'a> {
    files: &'a HashMap<String, Member>,
    ids: HashSet<(&'static str, i64)>,
    total: u64,
    errors: ZipValidationErrors,
}

impl Validator<'_> {
    fn fail(&mut self, field: &str, rule: &'static str) {
        self.fail_with(field, rule, []);
    }

    fn fail_with<const N: usize>(
        &mut self,
        field: &str,
        rule: &'static str,
        values: [(&'static str, &str); N],
    ) {
        self.errors.0.insert(
            field.to_owned(),
            ZipValidationIssue {
                rule,
                values: values
                    .into_iter()
                    .map(|(key, value)| (key, value.into()))
                    .collect(),
            },
        );
    }

    fn model(&mut self, kind: &'static str, key: &str, value: &Value) {
        if !value.is_object() {
            let type_name = match value {
                Value::Null => "NULL",
                Value::Bool(_) => "boolean",
                Value::Number(number) if number.is_f64() => "double",
                Value::Number(_) => "integer",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => unreachable!(),
            };
            self.fail_with(key, "validation.zip_model_expected", [("type", type_name)]);
            return;
        }
        if value["name"].as_str().is_none_or(|name| name.trim().is_empty()) {
            self.fail(&format!("{key}.name"), "validation.required");
        }
        if matches!(kind, "book" | "chapter" | "page" | "image" | "attachment")
            && value["name"].as_str().is_some_and(|name| {
                !name.trim().is_empty()
                    && (name.chars().count() > 191 || crate::entities::validate_name(name).is_err())
            })
        {
            self.fail(&format!("{key}.name"), "validation.max.string");
        }
        if kind != "tag" && !value["id"].is_null() {
            match integer(&value["id"]) {
                Some(id) if self.ids.insert((kind, id)) => {}
                Some(_) => self.fail(&format!("{key}.id"), "validation.zip_unique"),
                None => self.fail(&format!("{key}.id"), "validation.integer"),
            }
        }
        let strings: &[&str] = match kind {
            "book" | "chapter" => &["description_html"],
            "page" => &["html", "markdown"],
            "tag" => &["value"],
            _ => &[],
        };
        for field in strings {
            if !value[field].is_null() && !value[field].is_string() {
                self.fail(&format!("{key}.{field}"), "validation.string");
            }
        }
        if matches!(kind, "page" | "chapter")
            && !value["priority"].is_null()
            && integer(&value["priority"]).is_none()
        {
            self.fail(&format!("{key}.priority"), "validation.integer");
        }
        match kind {
            "book" if !value["cover"].is_null() => {
                self.file(&format!("{key}.cover"), &value["cover"], ImageTypes::Raster)
            }
            "image" => {
                let types = if value["type"].as_str() == Some("drawio") {
                    ImageTypes::Png
                } else {
                    ImageTypes::Raster
                };
                self.file(&format!("{key}.file"), &value["file"], types);
                if !matches!(value["type"].as_str(), Some("gallery" | "drawio")) {
                    self.fail(&format!("{key}.type"), "validation.in");
                }
            }
            "attachment" => {
                if !value["file"].is_null() {
                    self.file(&format!("{key}.file"), &value["file"], ImageTypes::Any);
                } else if value["link"].is_null() {
                    self.fail(&format!("{key}.file"), "validation.required_without");
                }
                if !value["link"].is_null()
                    && value["link"]
                        .as_str()
                        .is_none_or(|link| crate::attachments::validate_import_link(link).is_err())
                {
                    self.fail(&format!("{key}.link"), "validation.safe_url");
                }
            }
            _ => {}
        }

        let relations: &[(&str, &str)] = match kind {
            "book" => &[("chapters", "chapter"), ("pages", "page"), ("tags", "tag")],
            "chapter" => &[("pages", "page"), ("tags", "tag")],
            "page" => &[
                ("attachments", "attachment"),
                ("images", "image"),
                ("tags", "tag"),
            ],
            _ => &[],
        };
        for &(field, child_kind) in relations {
            if let Some(children) = value.get(field) {
                if let Some(children) = children.as_array() {
                    for (index, child) in children.iter().enumerate() {
                        self.model(child_kind, &format!("{key}.{field}.{index}"), child);
                    }
                } else {
                    self.fail(&format!("{key}.{field}"), "validation.array");
                }
            }
        }
    }

    fn file(&mut self, key: &str, value: &Value, types: ImageTypes) {
        let Some(reference) = value.as_str().filter(|reference| safe_path(reference)) else {
            self.fail(key, "validation.zip_file");
            return;
        };
        let Some(bytes) = self.files.get(&format!("files/{reference}")) else {
            self.fail(key, "validation.zip_file");
            return;
        };
        self.total = self.total.saturating_add(bytes.len);
        let mime = bytes.mime;
        let allowed = match types {
            ImageTypes::Any => None,
            ImageTypes::Png if bytes.image_extension != Some("png") => Some("image/png"),
            ImageTypes::Raster if bytes.image_extension.is_none() => {
                Some("image/png, image/jpeg, image/gif, image/webp")
            }
            _ => None,
        };
        if let Some(allowed) = allowed {
            self.fail_with(
                key,
                "validation.zip_file_mime",
                [("validTypes", allowed), ("foundType", mime)],
            );
        }
    }
}

enum ImageTypes {
    Any,
    Png,
    Raster,
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    match infer::get(bytes)?.mime_type() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn zip(data: &str, entries: &[(&str, &[u8])]) -> zip::result::ZipResult<Vec<u8>> {
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("data.json", options)?;
        writer.write_all(data.as_bytes())?;
        for (name, bytes) in entries {
            writer.start_file(*name, options)?;
            writer.write_all(bytes)?;
        }
        Ok(writer.finish()?.into_inner())
    }

    #[test]
    fn rejects_escape_paths_symlinks_and_inflation() -> Result<(), Box<dyn std::error::Error>> {
        let data = r#"{"page":{"name":"A"}}"#;
        for path in ["/absolute", "files/../escape", "files\\wrong", "C:/file"] {
            let bytes = zip(data, &[(path, b"data")])?;
            assert!(
                ZipExportReader::validate(&bytes, 10_000)
                    .unwrap_err()
                    .0
                    .contains_key("format"),
                "{path}"
            );
        }
        let bytes = zip(data, &[("files/large", &vec![0; 20_000])])?;
        assert!(bytes.len() < 10_000);
        assert!(
            ZipExportReader::validate(&bytes, 10_000)
                .unwrap_err()
                .0
                .contains_key("format")
        );
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("data.json", SimpleFileOptions::default())?;
        writer.write_all(data.as_bytes())?;
        writer.add_symlink("files/link", "data.json", SimpleFileOptions::default())?;
        let bytes = writer.finish()?.into_inner();
        assert!(
            ZipExportReader::validate(&bytes, 10_000)
                .unwrap_err()
                .0
                .contains_key("format")
        );
        Ok(())
    }

    #[test]
    fn reports_nested_errors_and_repeated_file_uses() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = zip(
            r#"{"chapter":{"name":"Series","pages":[
          {"id":2,"name":"A","images":[{"name":"A","file":"missing","type":"gallery"}]},
          {"id":"2","name":"B"}
        ]}}"#,
            &[],
        )?;
        let errors = ZipExportReader::validate(&bytes, 10_000).unwrap_err();
        assert!(errors.0.contains_key("chapter.pages.0.images.0.file"));
        assert!(errors.0.contains_key("chapter.pages.1.id"));
        let attachments = vec![serde_json::json!({"name":"A","file":"doc"}); 12];
        let data = serde_json::json!({"page":{"name":"A","attachments":attachments}});
        let bytes = zip(&data.to_string(), &[("files/doc", &vec![0; 5_000])])?;
        assert!(
            ZipExportReader::validate(&bytes, 10_000)
                .unwrap_err()
                .0
                .contains_key("files")
        );
        Ok(())
    }
    #[test]
    fn upload_rejects_unsupported_archive_media_and_long_entity_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let data = serde_json::json!({"page":{"name":"x".repeat(192),"images":[
            {"type":"gallery","name":"AVIF","file":"photo.avif"},
            {"type":"drawio","name":"GIF","file":"draw.gif"}
        ]}});
        let packed = zip(
            &data.to_string(),
            &[
                ("files/photo.avif", b"\0\0\0\x18ftypavif\0\0\0\0avifmif1"),
                ("files/draw.gif", b"GIF89a"),
            ],
        )?;
        let errors = ZipExportReader::validate(&packed, 10_000).unwrap_err();
        for field in ["page.name", "page.images.0.file", "page.images.1.file"] {
            assert!(errors.0.contains_key(field), "{errors:?}");
        }
        Ok(())
    }
}
