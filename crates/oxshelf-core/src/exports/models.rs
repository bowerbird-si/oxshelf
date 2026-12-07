use serde::{Deserialize, Deserializer, Serialize, de};

// Wire models deliberately do not validate archive roots, file references or per-type ID
// uniqueness. Those are properties of a full import, not of its metadata projection.

// Imports accept decimal strings for numeric fields, but the wire model always
// serializes a present value as a number.
fn optional_integer<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Integer {
        Number(i64),
        Text(String),
    }

    Option::<Integer>::deserialize(deserializer)?
        .map(|value| match value {
            Integer::Number(number) => Ok(number),
            Integer::Text(text) => text.parse().map_err(de::Error::custom),
        })
        .transpose()
}

/// The top-level `data.json` written by BookStack.
///
/// ```
/// use oxshelf_core::exports::ZipExportEnvelope;
/// let archive: ZipExportEnvelope = serde_json::from_str(r#"{
///   "exported_at":"2026-12-07T10:00:00+00:00",
///   "instance":{"id":"","version":"v26.09.3"},
///   "page":{"name":"Runbook"}
/// }"#)?;
/// assert_eq!(archive.page.as_ref().map(|page| page.name.as_str()), Some("Runbook"));
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportEnvelope {
    /// Export timestamp in ISO 8601 format, optional when importing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    /// Source instance metadata, optional when importing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<ZipExportInstance>,
    /// Book root, when exporting a book.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<ZipExportBook>,
    /// Chapter root, when exporting a chapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<ZipExportChapter>,
    /// Page root, when exporting a page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<ZipExportPage>,
}

impl ZipExportEnvelope {
    /// Builds an export envelope for a book with required provenance metadata.
    #[must_use]
    pub fn for_book(
        exported_at: impl Into<String>,
        instance: ZipExportInstance,
        book: ZipExportBook,
    ) -> Self {
        Self {
            exported_at: Some(exported_at.into()),
            instance: Some(instance),
            book: Some(book),
            chapter: None,
            page: None,
        }
    }

    /// Builds an export envelope for a chapter with required provenance metadata.
    #[must_use]
    pub fn for_chapter(
        exported_at: impl Into<String>,
        instance: ZipExportInstance,
        chapter: ZipExportChapter,
    ) -> Self {
        Self {
            exported_at: Some(exported_at.into()),
            instance: Some(instance),
            book: None,
            chapter: Some(chapter),
            page: None,
        }
    }

    /// Builds an export envelope for a page with required provenance metadata.
    #[must_use]
    pub fn for_page(
        exported_at: impl Into<String>,
        instance: ZipExportInstance,
        page: ZipExportPage,
    ) -> Self {
        Self {
            exported_at: Some(exported_at.into()),
            instance: Some(instance),
            book: None,
            chapter: None,
            page: Some(page),
        }
    }
}

/// Source instance metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportInstance {
    /// Source instance setting, which may be empty.
    pub id: String,
    /// Source application version.
    pub version: String,
}

/// A portable book with direct chapters and loose pages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportBook {
    /// Archive-local book ID.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<i64>,
    /// Book name.
    pub name: String,
    /// HTML description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_html: Option<String>,
    /// Archive file reference for the cover.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Direct chapters.
    #[serde(default)]
    pub chapters: Vec<ZipExportChapter>,
    /// Direct pages outside chapters.
    #[serde(default)]
    pub pages: Vec<ZipExportPage>,
    /// Book tags.
    #[serde(default)]
    pub tags: Vec<ZipExportTag>,
}

/// A portable chapter and its pages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportChapter {
    /// Archive-local chapter ID.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<i64>,
    /// Chapter name.
    pub name: String,
    /// HTML description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_html: Option<String>,
    /// Ordering relative to other book children.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub priority: Option<i64>,
    /// Chapter pages.
    #[serde(default)]
    pub pages: Vec<ZipExportPage>,
    /// Chapter tags.
    #[serde(default)]
    pub tags: Vec<ZipExportTag>,
}

/// A portable page and its media.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportPage {
    /// Archive-local page ID.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<i64>,
    /// Page name.
    pub name: String,
    /// Rendered HTML body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// Original Markdown when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// Ordering among siblings.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub priority: Option<i64>,
    /// Page attachments.
    #[serde(default)]
    pub attachments: Vec<ZipExportAttachment>,
    /// Images referenced by the page.
    #[serde(default)]
    pub images: Vec<ZipExportImage>,
    /// Page tags.
    #[serde(default)]
    pub tags: Vec<ZipExportTag>,
}

/// A portable gallery or draw.io image.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportImage {
    /// Archive-local image ID.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<i64>,
    /// Image name.
    pub name: String,
    /// Archive file reference.
    pub file: String,
    /// BookStack image kind (`gallery` or `drawio`).
    pub r#type: String,
}

/// A portable attachment, stored as a file or external link.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportAttachment {
    /// Archive-local attachment ID.
    #[serde(
        default,
        deserialize_with = "optional_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<i64>,
    /// Attachment name.
    pub name: String,
    /// External URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Archive file reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// A portable name and optional value tag.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipExportTag {
    /// Tag name.
    pub name: String,
    /// Tag value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl ZipExportEnvelope {
    /// Strip content from all present roots, leaving the envelope and structure intact.
    pub fn metadata_only(&mut self) {
        if let Some(book) = &mut self.book {
            book.metadata_only();
        }
        if let Some(chapter) = &mut self.chapter {
            chapter.metadata_only();
        }
        if let Some(page) = &mut self.page {
            page.metadata_only();
        }
    }
}

impl ZipExportBook {
    /// Remove the description and cover and recursively strip child content.
    pub fn metadata_only(&mut self) {
        self.description_html = None;
        self.cover = None;
        for item in &mut self.chapters {
            item.metadata_only();
        }
        for item in &mut self.pages {
            item.metadata_only();
        }
        for item in &mut self.tags {
            item.metadata_only();
        }
    }
}

impl ZipExportChapter {
    /// Remove the description and recursively strip child content.
    pub fn metadata_only(&mut self) {
        self.description_html = None;
        for item in &mut self.pages {
            item.metadata_only();
        }
        for item in &mut self.tags {
            item.metadata_only();
        }
    }
}

impl ZipExportPage {
    /// Remove page bodies and strip attachment and tag content. Image entries are kept intact.
    pub fn metadata_only(&mut self) {
        self.html = None;
        self.markdown = None;
        for item in &mut self.attachments {
            item.metadata_only();
        }
        for item in &mut self.images {
            item.metadata_only();
        }
        for item in &mut self.tags {
            item.metadata_only();
        }
    }
}

impl ZipExportImage {
    /// Keep the image as-is, including its file reference, matching BookStack metadata.
    pub fn metadata_only(&mut self) {}
}

impl ZipExportAttachment {
    /// Remove link and file references, retaining the attachment identity.
    pub fn metadata_only(&mut self) {
        self.file = None;
        self.link = None;
    }
}

impl ZipExportTag {
    /// Remove the value, retaining the tag name.
    pub fn metadata_only(&mut self) {
        self.value = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn book() -> Value {
        json!({
            "exported_at":"2026-12-07T08:30:01+00:00",
            "instance":{"id":"fixture","version":"v26.09.3"},
            "book": {
                "id":1, "name":"Operations", "description_html":"<p>Book</p>", "cover":"cover.png",
                "tags":[{"name":"Book tag","value":"value"}],
                "pages":[{"name":"Loose page","markdown":"Hello", "attachments":[], "images":[], "tags":[]}],
                "chapters":[{
                    "id":2, "name":"Deploys", "description_html":"<p>Chapter</p>", "priority":4, "tags":[],
                    "pages":[{
                        "id":3, "name":"Deploy", "html":"<p>Page</p>", "markdown":"Text", "priority":-2,
                        "tags":[{"name":"Page tag","value":""}],
                        "images":[{"id":5,"name":"Diagram","file":"diagram.png","type":"drawio"}],
                        "attachments":[
                            {"id":5,"name":"Manual","file":"manual.pdf"},
                            {"name":"External","link":"https://example.test"}
                        ]
                    }]
                }]
            }
        })
    }

    #[test]
    fn bookstack_wire_round_trip_preserves_empty_arrays_and_field_names() -> serde_json::Result<()> {
        let original = book();
        let data: ZipExportEnvelope = serde_json::from_value(original.clone())?;
        assert_eq!(serde_json::to_value(data)?, original);
        Ok(())
    }

    #[test]
    fn imports_book_without_export_metadata() -> serde_json::Result<()> {
        let data: ZipExportEnvelope = serde_json::from_str(r#"{"book":{"name":"Operations"}}"#)?;
        assert_eq!(data.exported_at, None);
        assert_eq!(data.instance, None);
        assert_eq!(
            data.book.as_ref().map(|book| book.name.as_str()),
            Some("Operations")
        );
        Ok(())
    }

    #[test]
    fn export_constructors_always_emit_provenance_metadata() -> serde_json::Result<()> {
        let instance = ZipExportInstance {
            id: "inst-1".into(),
            version: "v26.09.3".into(),
        };
        let ts = "2026-12-07T08:30:01+00:00";
        for (root, envelope) in [
            (
                "book",
                ZipExportEnvelope::for_book(
                    ts,
                    instance.clone(),
                    ZipExportBook {
                        name: "Operations".into(),
                        ..Default::default()
                    },
                ),
            ),
            (
                "chapter",
                ZipExportEnvelope::for_chapter(
                    ts,
                    instance.clone(),
                    ZipExportChapter {
                        name: "Deploys".into(),
                        ..Default::default()
                    },
                ),
            ),
            (
                "page",
                ZipExportEnvelope::for_page(
                    ts,
                    instance,
                    ZipExportPage {
                        name: "Runbook".into(),
                        ..Default::default()
                    },
                ),
            ),
        ] {
            let wire = serde_json::to_value(envelope)?;
            assert_eq!(wire["exported_at"], ts);
            assert_eq!(wire["instance"]["id"], "inst-1");
            assert_eq!(wire["instance"]["version"], "v26.09.3");
            assert!(wire.get(root).is_some());
        }
        Ok(())
    }

    #[test]
    fn decimal_strings_and_numeric_ids_and_priorities_serialize_as_numbers() -> serde_json::Result<()> {
        let original = book();
        for pointer in [
            "/book/id",
            "/book/chapters/0/id",
            "/book/chapters/0/priority",
            "/book/chapters/0/pages/0/id",
            "/book/chapters/0/pages/0/priority",
            "/book/chapters/0/pages/0/images/0/id",
            "/book/chapters/0/pages/0/attachments/0/id",
        ] {
            let Some(number) = original.pointer(pointer).and_then(Value::as_i64) else {
                panic!("fixture is missing a number at {pointer}");
            };
            for (input, valid) in [
                (json!(number), true),
                (json!(number.to_string()), true),
                (json!("abc"), false),
                (json!("4.0"), false),
                (json!(4.0), false),
            ] {
                let mut wire = original.clone();
                let Some(field) = wire.pointer_mut(pointer) else {
                    panic!("fixture is missing {pointer}");
                };
                *field = input;
                let parsed = serde_json::from_value::<ZipExportEnvelope>(wire);
                if valid {
                    assert_eq!(serde_json::to_value(parsed?)?, original, "{pointer}");
                } else {
                    assert!(parsed.is_err(), "{pointer} accepted an invalid integer");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn metadata_projection_keeps_structure_and_exact_image_metadata() -> serde_json::Result<()> {
        let mut data: ZipExportEnvelope = serde_json::from_value(book())?;
        data.metadata_only();
        assert_eq!(
            serde_json::to_value(data)?,
            json!({
                "exported_at":"2026-12-07T08:30:01+00:00",
                "instance":{"id":"fixture","version":"v26.09.3"},
                "book":{
                    "id":1,"name":"Operations","tags":[{"name":"Book tag"}],
                    "pages":[{"name":"Loose page","attachments":[],"images":[],"tags":[]}],
                    "chapters":[{
                        "id":2,"name":"Deploys","priority":4,"tags":[],
                        "pages":[{
                            "id":3,"name":"Deploy","priority":-2,
                            "tags":[{"name":"Page tag"}],
                            "images":[{"id":5,"name":"Diagram","file":"diagram.png","type":"drawio"}],
                            "attachments":[{"id":5,"name":"Manual"},{"name":"External"}]
                        }]
                    }]
                }
            })
        );
        Ok(())
    }

    #[test]
    fn nullable_fields_are_omitted_and_missing_relationships_are_empty() -> serde_json::Result<()> {
        let page: ZipExportPage = serde_json::from_value(json!({"name":"A","id":null,"markdown":null}))?;
        assert_eq!(
            serde_json::to_value(page)?,
            json!({"name":"A","attachments":[],"images":[],"tags":[]})
        );
        assert!(
            serde_json::from_value::<ZipExportImage>(json!({"name":"missing file","type":"gallery"}))
                .is_err()
        );
        assert!(serde_json::from_value::<ZipExportChapter>(json!({"id":4})).is_err());
        Ok(())
    }
}
