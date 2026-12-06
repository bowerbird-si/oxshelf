//! Editor selection and content projection for a page or current-user draft.

use crate::{
    DomainResult,
    markdown::{html_to_markdown, markdown_to_html},
};

/// A stock BookStack page editor.
///
/// ```
/// use oxshelf_core::editors::Editor;
/// assert_eq!(Editor::resolve("", "markdown", None).as_str(), "markdown");
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Editor {
    /// Legacy TinyMCE editor and fallback.
    #[default]
    TinyMce,
    /// Lexical WYSIWYG editor.
    Lexical,
    /// CodeMirror Markdown editor.
    Markdown,
}

impl Editor {
    /// Resolves a stored editor, falling back to the setting and then TinyMCE.
    /// Pass a request override only after checking `EditorChange`.
    ///
    /// ```
    /// use oxshelf_core::editors::Editor;
    /// assert_eq!(Editor::resolve("wysiwyg", "markdown", Some("markdown-clean")), Editor::Markdown);
    /// ```
    pub fn resolve(stored: &str, setting: &str, requested: Option<&str>) -> Self {
        requested
            .and_then(|editor| match editor {
                "markdown-clean" | "markdown-stable" => Some(Self::Markdown),
                value => Self::parse(value),
            })
            .or_else(|| Self::parse(stored))
            .or_else(|| Self::parse(setting))
            .unwrap_or_default()
    }

    /// Parses a persisted editor identifier.
    ///
    /// ```
    /// use oxshelf_core::editors::Editor;
    /// assert_eq!(Editor::parse("wysiwyg2024"), Some(Editor::Lexical));
    /// ```
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "wysiwyg" => Some(Self::TinyMce),
            "wysiwyg2024" => Some(Self::Lexical),
            "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    /// Returns the identifier consumed by stock editor JavaScript and forms.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::editors::Editor::TinyMce.as_str(), "wysiwyg");
    /// ```
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TinyMce => "wysiwyg",
            Self::Lexical => "wysiwyg2024",
            Self::Markdown => "markdown",
        }
    }

    /// Projects HTML and Markdown for editing without changing persisted content.
    /// The caller first overlays the current user's draft, if one exists.
    ///
    /// ```
    /// use oxshelf_core::editors::Editor;
    /// let (_, markdown) = Editor::Markdown.content("<h1>Title</h1>".into(), String::new(), Some("markdown-clean"))?;
    /// assert_eq!(markdown, "# Title");
    /// # Ok::<(), oxshelf_core::DomainError>(())
    /// ```
    pub fn content(
        self,
        html: String,
        markdown: String,
        requested: Option<&str>,
    ) -> DomainResult<(String, String)> {
        let html_only = !html.is_empty() && markdown.is_empty();
        match self {
            Self::Markdown if html_only && requested == Some("markdown-clean") => {
                let converted = html_to_markdown(&html)?;
                Ok((html, converted))
            }
            Self::Markdown => Ok((html, markdown)),
            _ if !html_only => Ok((markdown_to_html(&markdown)?, markdown)),
            _ => Ok((html, markdown)),
        }
    }
}
