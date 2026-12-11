//! BookStack's Markdown and HTML editor conversions.

use std::{
    borrow::Cow,
    sync::{Arc, OnceLock},
};

use laravel_rust_html_to_markdown as htm;
use laravel_rust_markdown_core as md;
use serde_json::json;

use crate::{DomainError, DomainResult, entities::ContentOptions};

pub(crate) const MAX_CONVERSION_BYTES: usize = 2 * 1024 * 1024;

struct Strike;

impl md::NodeRenderer for Strike {
    fn render(
        &self,
        node: &md::NodeRef<'_>,
        ctx: &mut md::RenderContext<'_, '_>,
    ) -> Result<Option<String>, md::MarkdownError> {
        Ok(Some(
            md::HtmlElement::new("s", ctx.render_children(node)?).to_string(),
        ))
    }
}

struct TaskListItem;

impl md::NodeRenderer for TaskListItem {
    fn render(
        &self,
        node: &md::NodeRef<'_>,
        ctx: &mut md::RenderContext<'_, '_>,
    ) -> Result<Option<String>, md::MarkdownError> {
        let marker = node
            .first_child()
            .filter(|child| child.kind() == md::NodeKind::Paragraph)
            .and_then(|paragraph| paragraph.first_child());
        if marker.is_some_and(|child| child.kind() == md::NodeKind::TaskListItemMarker) {
            return ctx
                .render_default_with_attribute(node, "class", "task-list-item")
                .map(Some);
        }
        Ok(None)
    }
}

/// Renders BookStack Markdown and purifies the resulting HTML.
///
/// ```
/// use oxshelf_core::markdown::markdown_to_html;
/// assert!(markdown_to_html("~~old~~")?.contains("<s>old</s>"));
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn markdown_to_html(markdown: &str) -> DomainResult<String> {
    Ok(ContentOptions::default().prepare(&render_markdown(markdown)?)?.1)
}

pub(crate) fn render_markdown(markdown: &str) -> DomainResult<String> {
    if markdown.len() > MAX_CONVERSION_BYTES {
        return Err(DomainError::Invalid("Markdown exceeds the conversion byte limit"));
    }
    static CONVERTER: OnceLock<md::MarkdownConverter> = OnceLock::new();
    let converter = CONVERTER.get_or_init(|| {
        let mut env = md::Environment::new(md::MarkdownConfig {
            max_input_bytes: Some(MAX_CONVERSION_BYTES),
            html_input: md::HtmlInput::Allow,
            allow_unsafe_links: false,
            extensions: vec![
                md::Extension::CommonMarkCore,
                md::Extension::Table,
                md::Extension::TaskList,
                md::Extension::Strikethrough,
            ],
            ..Default::default()
        });
        env.add_renderer(md::NodeKind::Strikethrough, Arc::new(Strike), 0)
            .add_renderer(md::NodeKind::ListItem, Arc::new(TaskListItem), 10);
        md::MarkdownConverter::new(env)
    });
    converter
        .convert(markdown)
        .map(md::RenderedContent::into_content)
        .map_err(|_| DomainError::Invalid("Markdown could not be rendered"))
}

#[derive(Clone, Copy)]
enum HtmlOverride {
    Checkbox,
    Div,
    Image,
    Paragraph,
    SpacedFallback,
}

impl htm::Converter for HtmlOverride {
    fn supported_tags(&self) -> &[&str] {
        match self {
            Self::Checkbox => &["input"],
            Self::Div => &["div"],
            Self::Image => &["img"],
            Self::Paragraph => &["p"],
            Self::SpacedFallback => &["summary", "iframe"],
        }
    }

    fn kind(&self) -> htm::ConverterKind {
        match self {
            Self::Div => htm::ConverterKind::Div,
            Self::SpacedFallback => htm::ConverterKind::Default,
            _ => htm::ConverterKind::Standard,
        }
    }

    fn convert(
        &self,
        element: &htm::Element<'_>,
        ctx: &mut htm::ConversionContext<'_>,
    ) -> Result<String, htm::HtmlToMarkdownError> {
        use htm::converters::{DivConverter, ImageConverter, ParagraphConverter};
        let attr = |name| element.attribute_or_empty(name);
        let diagram = |element: &htm::Element<'_>| php_nonempty(element.attribute_or_empty("drawio-diagram"));
        match self {
            Self::Checkbox if attr("type").eq_ignore_ascii_case("checkbox") => {
                Ok(if attr("checked") == "checked" {
                    " [x] "
                } else {
                    " [ ] "
                }
                .into())
            }
            Self::Checkbox => Ok(element.value()),
            Self::Div if diagram(element) => Ok(format!(
                "<div drawio-diagram=\"{}\">{}</div>\n\n",
                escape(attr("drawio-diagram")),
                element.value()
            )),
            Self::Div => DivConverter.convert(element, ctx),
            Self::Image if element.parent().as_ref().is_some_and(diagram) => {
                let src = attr("src");
                let src = if safe_image_url(src) { src } else { "" };
                Ok(format!(
                    "<img src=\"{}\" alt=\"{}\"/>",
                    escape(src),
                    escape(attr("alt"))
                ))
            }
            Self::Image => ImageConverter.convert(element, ctx),
            Self::Paragraph if attr("class").contains("callout") => Ok(format!(
                "<p class=\"{}\">{}</p>\n\n",
                escape(attr("class")),
                element.value()
            )),
            Self::Paragraph => ParagraphConverter.convert(element, ctx),
            Self::SpacedFallback => Ok(format!(
                "{}\n\n",
                htm::decode_entities(&element.children_as_string())
            )),
        }
    }
}

fn php_nonempty(value: &str) -> bool {
    !matches!(value, "" | "0")
}

fn safe_image_url(value: &str) -> bool {
    if value.contains(['\\', '<', '>']) || value.chars().any(char::is_control) {
        return false;
    }
    static BASE: OnceLock<Option<url::Url>> = OnceLock::new();
    BASE.get_or_init(|| url::Url::parse("https://example.invalid/").ok())
        .as_ref()
        .and_then(|base| base.join(value).ok())
        .is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

pub(crate) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Converts HTML to the Markdown shown in BookStack's clean editor switch.
/// The output is editor source, not display HTML. Use [markdown_to_html] for display.
///
/// ```
/// use oxshelf_core::markdown::html_to_markdown;
/// assert_eq!(html_to_markdown("<h2>Notes</h2>")?, "## Notes");
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn html_to_markdown(html: &str) -> DomainResult<String> {
    if html.len() > MAX_CONVERSION_BYTES {
        return Err(DomainError::Invalid("HTML exceeds the conversion byte limit"));
    }
    static PRE: OnceLock<Result<regex::Regex, regex::Error>> = OnceLock::new();
    let pre = PRE
        .get_or_init(|| regex::Regex::new(r"<pre .*?>"))
        .as_ref()
        .map_err(|_| DomainError::Invalid("invalid preformatted tag pattern"))?;
    let html = if html.contains("\r\n") {
        Cow::Owned(html.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(html)
    };
    let html = pre.replace_all(&html, "<pre>");
    let mut env = htm::Environment::create_default(htm::Configuration::new(
        [
            ("header_style".into(), json!("atx")),
            ("suppress_errors".into(), json!(true)),
            ("strip_tags".into(), json!(false)),
            ("strip_placeholder_links".into(), json!(false)),
            ("bold_style".into(), json!("**")),
            ("italic_style".into(), json!("*")),
            ("remove_nodes".into(), json!("")),
            ("hard_break".into(), json!(false)),
            ("list_item_style".into(), json!("-")),
            ("preserve_comments".into(), json!(false)),
            ("use_autolinks".into(), json!(false)),
            ("table_pipe_escape".into(), json!("\\|")),
            ("table_caption_side".into(), json!("top")),
        ]
        .into_iter()
        .collect(),
    ));
    for converter in [
        HtmlOverride::Checkbox,
        HtmlOverride::Div,
        HtmlOverride::Image,
        HtmlOverride::Paragraph,
        HtmlOverride::SpacedFallback,
    ] {
        env.add_converter(converter);
    }
    htm::HtmlConverter::with_environment(env)
        .convert(&html)
        .map_err(|_| DomainError::Invalid("HTML could not be converted to Markdown"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_conversion_inputs_are_rejected() {
        let input = "é".repeat(MAX_CONVERSION_BYTES / 2 + 1);
        assert!(matches!(
            render_markdown(&input),
            Err(DomainError::Invalid("Markdown exceeds the conversion byte limit"))
        ));
        let html = format!(
            "<pre class='test'>
{input}</pre>"
        );
        assert!(matches!(
            html_to_markdown(&html),
            Err(DomainError::Invalid("HTML exceeds the conversion byte limit"))
        ));
    }
}
