use serde_json::{Map, Value};

/// A schema-v1 document that has passed structural and resource validation.
///
/// ```
/// let doc = oxshelf_core::doc::parse_and_validate(br#"{"type":"doc"}"#)?;
/// assert_eq!(doc.as_json()["type"], "doc");
/// # Ok::<(), oxshelf_core::doc::DocValidationError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Doc {
    pub(super) json: Value,
    pub(super) root: Node,
}

impl PartialEq for Doc {
    fn eq(&self, other: &Self) -> bool {
        self.json == other.json
    }
}

impl Eq for Doc {}

impl Doc {
    /// Borrows the validated ProseMirror representation.
    ///
    /// ```
    /// let result = oxshelf_core::doc::from_html("<p>Hello</p>");
    /// assert_eq!(result.doc.as_json()["type"], "doc");
    /// ```
    pub fn as_json(&self) -> &Value {
        &self.json
    }

    pub(crate) fn semantically_eq(&self, other: &Self) -> bool {
        node_json_semantically_eq(&self.json, &other.json)
    }

    pub(crate) fn has_block_only_scene(&self) -> bool {
        node_has_block_only_scene(&self.json)
    }

    pub(super) fn empty() -> Self {
        Self {
            json: serde_json::json!({"type": "doc"}),
            root: Node {
                kind: Kind::Doc,
                attrs: Attributes::default(),
                text: String::new(),
                marks: vec![],
                children: vec![],
            },
        }
    }
}

macro_rules! names {
    ($name:ident { $($variant:ident => $spelling:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(super) enum $name { $($variant),+ }

        impl $name {
            pub(super) fn parse(value: &str) -> Option<Self> {
                match value { $($spelling => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

names!(Kind {
    Doc => "doc", Paragraph => "paragraph", Heading => "heading", BulletList => "bulletList",
    OrderedList => "orderedList", ListItem => "listItem", TaskList => "taskList", TaskItem => "taskItem",
    Blockquote => "blockquote", CodeBlock => "codeBlock", HorizontalRule => "horizontalRule",
    Table => "table", TableRow => "tableRow", TableHeader => "tableHeader", TableCell => "tableCell",
    Image => "image", Callout => "callout", Details => "details", Drawing => "drawing",
    IncludeTag => "includeTag", Wikilink => "wikilink", Mention => "mention", Mermaid => "mermaid",
    Text => "text", HardBreak => "hardBreak",
});
names!(MarkKind {
    Bold => "bold", Italic => "italic", Strike => "strike", Code => "code", Underline => "underline", Link => "link",
});

names!(CalloutKind {
    Info => "info", Success => "success", Warning => "warning", Danger => "danger",
});
names!(DrawingKind { Excalidraw => "excalidraw", Drawio => "drawio" });
names!(LinkTarget { Blank => "_blank", Same => "_self" });

impl CalloutKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

impl DrawingKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Excalidraw => "excalidraw",
            Self::Drawio => "drawio",
        }
    }
}

impl LinkTarget {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Blank => "_blank",
            Self::Same => "_self",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LinkAttributes {
    pub(super) href: Option<String>,
    pub(super) title: Option<String>,
    pub(super) target: Option<LinkTarget>,
}

impl LinkAttributes {
    pub(super) fn from_validated(attrs: &Map<String, Value>) -> Self {
        Self {
            href: string(attrs, "href"),
            title: string(attrs, "title"),
            target: attrs
                .get("target")
                .and_then(Value::as_str)
                .and_then(LinkTarget::parse),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Mark {
    pub(super) kind: MarkKind,
    pub(super) link: Option<LinkAttributes>,
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub(super) kind: Kind,
    pub(super) attrs: Attributes,
    pub(super) text: String,
    pub(super) marks: Vec<Mark>,
    pub(super) children: Vec<Node>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Attributes {
    pub(super) id: Option<String>,
    pub(super) language: Option<String>,
    pub(super) src: Option<String>,
    pub(super) alt: Option<String>,
    pub(super) title: Option<String>,
    pub(super) target: Option<String>,
    pub(super) label: Option<String>,
    pub(super) summary: Option<String>,
    pub(super) code: Option<String>,
    pub(super) callout: Option<CalloutKind>,
    pub(super) drawing: Option<DrawingKind>,
    pub(super) diagram_id: Option<String>,
    pub(super) level: Option<u32>,
    pub(super) start: Option<u32>,
    pub(super) colspan: Option<u32>,
    pub(super) rowspan: Option<u32>,
    pub(super) user_id: Option<u32>,
    pub(super) checked: bool,
    pub(super) open: bool,
}

impl Attributes {
    pub(super) fn from_validated(kind: Kind, attrs: &Map<String, Value>) -> Self {
        let number = |key| {
            attrs
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
        };
        let flag = |key| attrs.get(key).and_then(Value::as_bool).unwrap_or_default();
        let kind_attr = attrs.get("kind").and_then(Value::as_str);
        let callout = kind_attr
            .filter(|_| kind == Kind::Callout)
            .and_then(CalloutKind::parse);
        let drawing = kind_attr
            .filter(|_| kind == Kind::Drawing)
            .and_then(DrawingKind::parse);
        Self {
            id: string(attrs, "id"),
            language: string(attrs, "language"),
            src: string(attrs, "src"),
            alt: string(attrs, "alt"),
            title: string(attrs, "title"),
            target: string(attrs, "target"),
            label: string(attrs, "label"),
            summary: string(attrs, "summary"),
            code: string(attrs, "code"),
            callout,
            drawing,
            // Arbitrary scene JSON is retained only in the document source.
            // Only a numeric legacy diagram ID reaches the reader projection.
            diagram_id: attrs
                .get("scene")
                .and_then(Value::as_str)
                .filter(|s| drawing == Some(DrawingKind::Drawio) && s.parse::<u64>().is_ok())
                .map(str::to_owned),
            level: number("level"),
            start: number("start"),
            colspan: number("colspan"),
            rowspan: number("rowspan"),
            user_id: number("userId"),
            checked: flag("checked"),
            open: flag("open"),
        }
    }
}

fn string(attrs: &Map<String, Value>, key: &str) -> Option<String> {
    attrs.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn is_unit_default_attr(kind: &str, key: &str, value: &Value) -> bool {
    value.as_u64() == Some(1)
        && ((kind == "orderedList" && key == "start")
            || (matches!(kind, "tableCell" | "tableHeader") && matches!(key, "colspan" | "rowspan")))
}

fn attrs_semantically_eq(kind: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    let empty = Map::new();
    let a = a.and_then(Value::as_object).unwrap_or(&empty);
    let b = b.and_then(Value::as_object).unwrap_or(&empty);
    let keys_match = |left: &Map<String, Value>, right: &Map<String, Value>| {
        left.iter().all(|(k, lv)| match right.get(k) {
            Some(rv) => lv == rv,
            None => is_unit_default_attr(kind, k, lv),
        })
    };
    keys_match(a, b) && keys_match(b, a)
}

fn node_has_block_only_scene(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.get("type").and_then(Value::as_str) == Some("drawing")
        && let Some(attrs) = obj.get("attrs").and_then(Value::as_object)
        && let Some(scene) = attrs.get("scene").filter(|v| !v.is_null())
    {
        let drawio_numeric_id = attrs.get("kind").and_then(Value::as_str) == Some("drawio")
            && scene.as_str().is_some_and(|s| s.parse::<u64>().is_ok());
        if !drawio_numeric_id {
            return true;
        }
    }
    obj.get("content")
        .and_then(Value::as_array)
        .is_some_and(|children| children.iter().any(node_has_block_only_scene))
}

fn text_marks(node: &Map<String, Value>) -> Option<&[Value]> {
    node.get("marks")
        .and_then(Value::as_array)
        .filter(|marks| !marks.is_empty())
        .map(Vec::as_slice)
}

fn as_text_node(value: &Value) -> Option<(&str, Option<&[Value]>)> {
    let obj = value.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    let text = obj.get("text").and_then(Value::as_str)?;
    Some((text, text_marks(obj)))
}

fn children_semantically_eq(ac: &[Value], bc: &[Value]) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    while i < ac.len() && j < bc.len() {
        if let (Some((_, marks_a)), Some((_, marks_b))) = (as_text_node(&ac[i]), as_text_node(&bc[j])) {
            if marks_a != marks_b {
                return false;
            }
            let start_i = i;
            while i < ac.len() && as_text_node(&ac[i]).is_some_and(|(_, m)| m == marks_a) {
                i += 1;
            }
            let start_j = j;
            while j < bc.len() && as_text_node(&bc[j]).is_some_and(|(_, m)| m == marks_b) {
                j += 1;
            }
            let bytes_a = ac[start_i..i]
                .iter()
                .filter_map(|n| n.get("text").and_then(Value::as_str))
                .flat_map(str::bytes);
            let bytes_b = bc[start_j..j]
                .iter()
                .filter_map(|n| n.get("text").and_then(Value::as_str))
                .flat_map(str::bytes);
            if !bytes_a.eq(bytes_b) {
                return false;
            }
        } else {
            if !node_json_semantically_eq(&ac[i], &bc[j]) {
                return false;
            }
            i += 1;
            j += 1;
        }
    }
    i == ac.len() && j == bc.len()
}

fn node_json_semantically_eq(a: &Value, b: &Value) -> bool {
    let (Some(ao), Some(bo)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let kind = ao.get("type").and_then(Value::as_str).unwrap_or_default();
    if ao.get("type") != bo.get("type")
        || ao.get("text") != bo.get("text")
        || text_marks(ao) != text_marks(bo)
        || !attrs_semantically_eq(kind, ao.get("attrs"), bo.get("attrs"))
    {
        return false;
    }
    let ac = ao.get("content").and_then(Value::as_array);
    let bc = bo.get("content").and_then(Value::as_array);
    match (ac, bc) {
        (Some(ac), Some(bc)) => children_semantically_eq(ac, bc),
        (None, None) => true,
        (Some(list), None) | (None, Some(list)) => list.is_empty(),
    }
}
