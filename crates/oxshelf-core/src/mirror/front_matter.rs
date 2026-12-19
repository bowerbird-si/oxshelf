//! Markdown front matter and normalization to wiki field values.
//!
//! ```
//! let document = oxshelf_core::mirror::front_matter::parse("guide.md", b"# Guide", "id")?;
//! assert_eq!(document.body, "# Guide");
//! # Ok::<(), oxshelf_core::mirror::front_matter::FrontMatterError>(())
//! ```

use super::scan::MAX_FRONT_MATTER_BYTES;
use crate::{
    collaboration::{Tag, normalize_tags},
    entities::validate_name,
    knowledge_graph::{WorkflowStatus, validate_frontmatter},
};
use laravel_rust_yaml_core::{ParseFlags, Yaml, YamlValue};
use serde_json::{Map, Value};

/// A document's Markdown body and typed metadata.
///
/// ```
/// use oxshelf_core::mirror::front_matter::parse;
/// assert!(parse("guide.md", b"# Guide", "id")?.title.is_none());
/// # Ok::<(), oxshelf_core::mirror::front_matter::FrontMatterError>(())
/// ```
#[derive(Debug)]
pub struct Parsed<'a> {
    /// Markdown after the front matter.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.body;
    /// # }
    /// ```
    pub body: &'a str,
    /// Explicit identity with its id namespace.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.identity;
    /// # }
    /// ```
    pub identity: Option<String>,
    /// Normalized title override.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.title;
    /// # }
    /// ```
    pub title: Option<String>,
    /// Normalized tags in their write order.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.tags;
    /// # }
    /// ```
    pub tags: Vec<Tag>,
    /// Recognized workflow status.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.status;
    /// # }
    /// ```
    pub status: Option<WorkflowStatus>,
    /// Description for a chapter README.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.description;
    /// # }
    /// ```
    pub description: Option<String>,
    /// Validated object stored as front matter.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.extra;
    /// # }
    /// ```
    pub extra: Value,
    /// Unrecognized status retained in the object.
    ///
    /// ```
    /// # fn example(parsed: oxshelf_core::mirror::front_matter::Parsed<'_>) {
    /// let _ = parsed.unknown_status;
    /// # }
    /// ```
    pub unknown_status: Option<Value>,
}

/// A source document could not be parsed or stored.
///
/// ```
/// use oxshelf_core::mirror::front_matter::parse;
/// assert!(parse("guide.md", b"---\n[]\n---", "id").is_err());
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FrontMatterError {
    /// Source bytes are invalid UTF-8.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::front_matter::FrontMatterError::Encoding("guide.md".into());
    /// ```
    #[error("{0}: Markdown must be UTF-8")]
    Encoding(String),
    /// The closed YAML block exceeds the byte limit.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::front_matter::FrontMatterError::Limit("guide.md".into());
    /// ```
    #[error("{0}: front matter exceeds 64 KiB")]
    Limit(String),
    /// YAML parsing failed.
    ///
    /// ```
    /// use oxshelf_core::mirror::front_matter::{parse, FrontMatterError};
    /// assert!(matches!(parse("guide.md", b"---\nx: [\n---", "id"), Err(FrontMatterError::Yaml(..))));
    /// ```
    #[error("{0}: {1}")]
    Yaml(String, #[source] laravel_rust_yaml_core::ParseError),
    /// A named metadata constraint failed.
    ///
    /// ```
    /// let _ = oxshelf_core::mirror::front_matter::FrontMatterError::Invalid("guide.md".into(), "invalid identity");
    /// ```
    #[error("{0}: {1}")]
    Invalid(String, &'static str),
}

fn split(text: &str) -> (Option<&str>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\r\n")
        .or_else(|| text.strip_prefix("---\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line.trim_end_matches(['\r', '\n']), "---" | "...") {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

fn parse_yaml(
    path: &str,
    yaml: &str,
) -> Result<(laravel_rust_yaml_core::YamlMapping, Map<String, Value>), FrontMatterError> {
    if yaml.len() > MAX_FRONT_MATTER_BYTES {
        return Err(FrontMatterError::Limit(path.into()));
    }
    let top = Yaml::parse(
        yaml,
        ParseFlags::DATETIME | ParseFlags::CUSTOM_TAGS | ParseFlags::EXCEPTION_ON_INVALID_TYPE,
    )
    .map_err(|error| FrontMatterError::Yaml(path.into(), error))?;
    let YamlValue::Mapping(mapping) = top else {
        return Err(FrontMatterError::Invalid(
            path.into(),
            "front matter must be a YAML mapping",
        ));
    };
    let object = json_map(&mapping).ok_or_else(|| {
        FrontMatterError::Invalid(
            path.into(),
            "front matter contains values that cannot be represented as JSON",
        )
    })?;
    Ok((mapping, object))
}

fn json_map(mapping: &laravel_rust_yaml_core::YamlMapping) -> Option<Map<String, Value>> {
    let mut object = Map::new();
    for (key, value) in mapping {
        if object.insert(key.to_key_string(), json_value(value)?).is_some() {
            return None;
        }
    }
    Some(object)
}

fn json_value(value: &YamlValue) -> Option<Value> {
    Some(match value {
        YamlValue::Null => Value::Null,
        YamlValue::Bool(value) => Value::Bool(*value),
        YamlValue::Int(value) => Value::from(*value),
        YamlValue::Float(value) => Value::Number(serde_json::Number::from_f64(*value)?),
        YamlValue::String(value) => Value::String(value.clone()),
        YamlValue::DateTime(value) => Value::String(value.to_iso8601()),
        YamlValue::Mapping(value) => Value::Object(json_map(value)?),
        YamlValue::Sequence(value) => Value::Array(value.iter().map(json_value).collect::<Option<_>>()?),
        _ => return None,
    })
}

fn status(value: &Value) -> Option<WorkflowStatus> {
    Some(match value.as_str()?.trim().to_ascii_lowercase().as_str() {
        "verified" | "approved" | "current" => WorkflowStatus::Verified,
        "in_review" | "in-review" | "in review" | "review" => WorkflowStatus::InReview,
        "outdated" | "stale" | "deprecated" => WorkflowStatus::Outdated,
        "draft" | "wip" => WorkflowStatus::Draft,
        _ => return None,
    })
}

fn tags(value: Option<&YamlValue>) -> Option<Vec<Tag>> {
    let tags = match value {
        None => return Some(Vec::new()),
        Some(YamlValue::Sequence(list)) if list.len() <= 50 => list
            .iter()
            .map(|value| {
                let YamlValue::String(name) = value else {
                    return None;
                };
                Some(Tag {
                    name: name.clone(),
                    value: String::new(),
                })
            })
            .collect::<Option<Vec<_>>>()?,
        Some(YamlValue::Mapping(map)) if map.len() <= 50 => map
            .iter()
            .map(|(key, value)| {
                let YamlValue::String(value) = value else {
                    return None;
                };
                Some(Tag {
                    name: key.to_key_string(),
                    value: value.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?,
        _ => return None,
    };
    Some(
        normalize_tags(&tags)
            .ok()?
            .into_iter()
            .map(|(name, value)| Tag {
                name: name.into(),
                value: value.into(),
            })
            .collect(),
    )
}

/// Splits a Markdown document and validates its metadata.
///
/// ```
/// use oxshelf_core::mirror::front_matter::parse;
/// let document = parse("guide.md", b"---\nid: guide\n---\n# Guide", "id")?;
/// assert_eq!(document.identity.as_deref(), Some("id:guide"));
/// # Ok::<(), oxshelf_core::mirror::front_matter::FrontMatterError>(())
/// ```
pub fn parse<'a>(path: &str, bytes: &'a [u8], id_key: &str) -> Result<Parsed<'a>, FrontMatterError> {
    let invalid = |reason| FrontMatterError::Invalid(path.into(), reason);
    let text = std::str::from_utf8(bytes).map_err(|_| FrontMatterError::Encoding(path.into()))?;
    let (yaml, body) = split(text);
    let (mapping, mut object) = yaml
        .map(|yaml| parse_yaml(path, yaml))
        .transpose()?
        .unwrap_or_default();
    let identity = match mapping.get_str(id_key) {
        Some(YamlValue::String(value)) => Some(value.clone()),
        Some(YamlValue::Int(value)) => Some(value.to_string()),
        Some(_) => return Err(invalid("identity must be a string or integer")),
        None => None,
    };
    if identity
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > 200 || id.chars().any(char::is_control))
    {
        return Err(invalid(
            "identity must have 1–200 bytes and no control characters",
        ));
    }
    let title = match mapping.get_str("title") {
        Some(YamlValue::String(value)) => {
            validate_name(value).map_err(|_| invalid("title must have 1–191 characters"))?;
            Some(value.trim().to_owned())
        }
        _ => None,
    };
    let description = match mapping.get_str("description") {
        Some(YamlValue::String(value)) => Some(value.clone()),
        _ => None,
    };
    let tags = tags(mapping.get_str("tags")).ok_or_else(|| {
        invalid("tags must contain at most 50 names or name/value pairs of at most 191 characters each")
    })?;
    let status = object.get("status").and_then(status);
    let unknown_status = if status.is_none() {
        object.get("status").cloned()
    } else {
        None
    };
    for key in ["title", "tags", "status"] {
        if key != id_key && (key != "status" || status.is_some()) {
            object.remove(key);
        }
    }
    let extra = Value::Object(object);
    validate_frontmatter(&extra).map_err(|_| invalid("front matter must be a bounded JSON object"))?;
    Ok(Parsed {
        body,
        identity: identity.map(|id| format!("id:{id}")),
        title,
        tags,
        status,
        description,
        extra,
        unknown_status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_only_a_closed_first_line_block() {
        let doc = parse("a.md", b"\xef\xbb\xbf---\r\ntitle: One\r\n...\r\n# One", "id").unwrap();
        assert_eq!(doc.title.as_deref(), Some("One"));
        assert_eq!(doc.body, "# One");
        assert_eq!(parse("a.md", b"---\na: 1", "id").unwrap().body, "---\na: 1");
        assert_eq!(parse("a.md", b"---\n{}\n---", "id").unwrap().body, "");
    }

    #[test]
    fn maps_metadata_and_retains_unknown_status() {
        let doc = parse("a.md", b"---\nkey: 42\ntitle: ' One '\ntags: {label: ' value '}\nstatus: ' Later '\ndescription: Help\ndate: 2026-01-03\n3: true\n---\n", "key").unwrap();
        assert_eq!(doc.identity.as_deref(), Some("id:42"));
        assert_eq!(doc.title.as_deref(), Some("One"));
        assert_eq!(
            doc.tags,
            [Tag {
                name: "label".into(),
                value: "value".into()
            }]
        );
        assert_eq!(doc.unknown_status, Some(json!(" Later ")));
        assert_eq!(
            doc.extra,
            json!({"key":42,"status":" Later ","date":"2026-01-03T00:00:00+00:00","3":true,"description":"Help"})
        );
    }

    #[test]
    fn reads_standard_yaml_tags_as_the_plain_values_they_name() {
        let input = b"---\na: !!str blue\nb: !!int 3\nc: !!float 1.5\nd: !!bool true\ne: !!null\nf: ! text\ng: !!binary Ymx1ZQ==\nh: !!str 12\n---\n";
        let doc = parse("a.md", input, "id").unwrap();
        assert_eq!(
            doc.extra,
            json!({"a":"blue","b":3,"c":1.5,"d":true,"e":null,"f":"text","g":"blue","h":"12"})
        );
    }

    #[test]
    fn rejects_invalid_or_unrepresentable_metadata() {
        for yaml in [
            "[]",
            "null",
            "x: !custom value",
            "x: !php/object 'O:8:\"stdClass\":0:{}'",
            "x: !php/const PHP_EOL",
            "x: !php/enum Suit::Hearts",
            "x: !!binary /w==",
            "id: ''",
            "id: true",
            "id: 2026-01-03",
            "tags: [12]",
            "tags: [2026-01-03]",
        ] {
            let input = format!("---\n{yaml}\n---\n");
            let error = parse("a.md", input.as_bytes(), "id").unwrap_err();
            assert!(error.to_string().contains("a.md"), "{yaml}");
        }
        let input = format!("---\ntitle: {}\n---\n", "a".repeat(192));
        assert!(parse("a.md", input.as_bytes(), "id").is_err());
        let input = format!("---\n# {}\n---\n", "a".repeat(MAX_FRONT_MATTER_BYTES));
        assert!(matches!(
            parse("a.md", input.as_bytes(), "id"),
            Err(FrontMatterError::Limit(_))
        ));
    }
}
