use super::{ApiError, ApiRequest, ApiResult, invalid};
use crate::web::input::{ParsedBody, UploadedFile};
use oxshelf_core::collaboration::Tag;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) struct Input {
    values: Map<String, Value>,
    files: Vec<String>,
    errors: Map<String, Value>,
}

impl Input {
    pub(super) fn new(req: &ApiRequest<'_>) -> Self {
        let mut values = req
            .body
            .json_body
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut tags = BTreeMap::<usize, Map<String, Value>>::new();
        let mut books = BTreeMap::<usize, Value>::new();
        for (key, value) in req.body.form.0.iter().filter(|_| req.body.is_form) {
            if let Some(index) = key.strip_prefix("books[").and_then(|key| key.strip_suffix(']')) {
                if let Some(index) = form_index(index, &books) {
                    books.insert(index, json!(value));
                }
            } else if let Some((index, field)) =
                key.strip_prefix("tags[").and_then(|key| key.split_once("]["))
            {
                if let Some(field) = field
                    .strip_suffix(']')
                    .filter(|field| matches!(*field, "name" | "value"))
                    && let Some(index) = form_index(index, &tags)
                {
                    tags.entry(index)
                        .or_default()
                        .insert(field.to_owned(), json!(value));
                }
            } else {
                values.insert(key.clone(), json!(value));
            }
        }
        if !tags.is_empty() {
            values.insert(
                "tags".into(),
                Value::Array(tags.into_values().map(Value::Object).collect()),
            );
        }
        if !books.is_empty() {
            values.insert("books".into(), Value::Array(books.into_values().collect()));
        }
        Self {
            values,
            files: req
                .body
                .files
                .iter()
                .map(|file| file.field_name.clone())
                .collect(),
            errors: Map::new(),
        }
    }

    fn error(&mut self, field: &str, message: impl Into<String>) {
        self.errors
            .entry(field.to_owned())
            .or_insert_with(|| json!([message.into()]));
    }

    pub(super) fn finish(self) -> ApiResult<()> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(ApiError::validation(Value::Object(self.errors)))
        }
    }

    fn present(&self, key: &str) -> bool {
        self.has_file(key)
            || self.values.get(key).is_some_and(|value| match value {
                Value::Null => false,
                Value::String(value) => !value.trim().is_empty(),
                Value::Array(value) => !value.is_empty(),
                _ => true,
            })
    }

    pub(super) fn required(&mut self, field: &str) {
        if !self.present(field) {
            self.error(field, format!("The {} field is required.", label(field)));
        }
    }

    pub(super) fn either(&mut self, first: &str, second: &str) {
        if !self.present(first) && !self.present(second) {
            for (field, other) in [(first, second), (second, first)] {
                self.error(
                    field,
                    format!(
                        "The {} field is required when {} is not present.",
                        label(field),
                        label(other)
                    ),
                );
            }
        }
    }

    pub(super) fn string(&mut self, field: &str, min: usize, max: usize) -> Option<String> {
        match self.values.get(field) {
            None => None,
            Some(Value::String(value)) => {
                let value = value.trim().to_owned();
                let len = value.chars().count();
                if len < min {
                    self.error(
                        field,
                        format!("The {} must be at least {min} characters.", label(field)),
                    );
                } else if len > max {
                    self.error(
                        field,
                        format!("The {} may not be greater than {max} characters.", label(field)),
                    );
                }
                Some(value)
            }
            _ => {
                self.error(field, format!("The {} must be a string.", label(field)));
                None
            }
        }
    }

    pub(super) fn integer(&mut self, field: &str, nullable: bool) -> Option<i64> {
        match self.values.get(field) {
            None => None,
            Some(value)
                if nullable && (value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty())) =>
            {
                None
            }
            Some(value) => integer(value).or_else(|| {
                self.error(field, format!("The {} must be an integer.", label(field)));
                None
            }),
        }
    }

    pub(super) fn id(&mut self, field: &str, nullable: bool, positive: bool) -> Option<u64> {
        let value = self.integer(field, nullable)?;
        if positive && value < 1 {
            self.error(field, format!("The {} must be at least 1.", label(field)));
        }
        Some(u64::try_from(value).unwrap_or_default())
    }

    pub(super) fn priority(&mut self) -> Option<u32> {
        self.integer("priority", false).map(|id| {
            u32::try_from(id).unwrap_or_else(|_| {
                self.error("priority", "The priority must be between 0 and 4294967295.");
                0
            })
        })
    }

    pub(super) fn boolean(&mut self, key: &str) -> Option<bool> {
        match self.values.get(key) {
            None => None,
            Some(Value::Bool(value)) => Some(*value),
            Some(value) if value.as_i64() == Some(1) || value.as_str() == Some("1") => Some(true),
            Some(value) if value.as_i64() == Some(0) || value.as_str() == Some("0") => Some(false),
            _ => {
                self.error(key, format!("The {} field must be true or false.", label(key)));
                None
            }
        }
    }

    fn array(&mut self, key: &str) -> Option<&[Value]> {
        if self.values.get(key).is_some_and(|value| !value.is_array()) {
            self.error(key, format!("The {} must be an array.", label(key)));
        }
        self.values.get(key).and_then(Value::as_array).map(Vec::as_slice)
    }

    pub(super) fn tags(&mut self) -> Option<Vec<Tag>> {
        Some(
            self.array("tags")?
                .iter()
                .filter_map(|row| {
                    let name = row.get("name")?.as_str()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(Tag {
                        name: name.chars().take(191).collect(),
                        value: row
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim()
                            .chars()
                            .take(191)
                            .collect(),
                    })
                })
                .collect(),
        )
    }

    pub(super) fn books(&mut self) -> Option<Vec<u64>> {
        Some(
            self.array("books")?
                .iter()
                .filter_map(integer)
                .filter_map(|id| u64::try_from(id).ok())
                .collect(),
        )
    }

    pub(super) fn has(&self, field: &str) -> bool {
        self.values.contains_key(field) || self.has_file(field)
    }

    fn has_file(&self, field: &str) -> bool {
        self.files.iter().any(|name| name == field)
    }

    pub(super) fn file(&mut self, field: &str, nullable: bool) {
        let count = self.files.iter().filter(|name| name.as_str() == field).count();
        if count > 1
            || (count == 0
                && self
                    .values
                    .get(field)
                    .is_some_and(|val| !(nullable && (val.is_null() || val.as_str() == Some("")))))
        {
            self.error(
                field,
                format!("The {} must be provided as a valid file.", label(field)),
            );
        }
    }
}

fn label(field: &str) -> String {
    field.replace('_', " ")
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.trim().parse().ok())
}

fn form_index<T>(index: &str, values: &BTreeMap<usize, T>) -> Option<usize> {
    if index.is_empty() {
        values
            .last_key_value()
            .map_or(Some(0), |(key, _)| key.checked_add(1))
    } else {
        index.parse().ok()
    }
}

pub(super) fn take_file(body: &mut ParsedBody, key: &str) -> Option<UploadedFile> {
    let index = body.files.iter().position(|file| file.field_name == key)?;
    Some(body.files.swap_remove(index))
}

pub(super) async fn image_file(body: &mut ParsedBody, limit: u64) -> ApiResult<Option<(String, Vec<u8>)>> {
    use tokio::io::AsyncReadExt;
    let Some(file) = take_file(body, "image") else {
        return Ok(None);
    };
    if file.len > limit {
        return Err(invalid("image", "The image exceeds the raster upload limit."));
    }
    let mut bytes = Vec::new();
    file.file
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| invalid("image", "The image must be provided as a valid file."))?;
    if bytes.len() as u64 > limit {
        return Err(invalid("image", "The image exceeds the raster upload limit."));
    }
    Ok(Some((file.file_name, bytes)))
}
