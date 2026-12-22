//! Parse HTML fragments and track whether the tree reflects source markup without repairs.

use dom_query::Document;
use html5ever::{
    LocalName, QualName, TokenizerResult,
    buffer_queue::BufferQueue,
    local_name, ns,
    tokenizer::{EndTag, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts},
    tree_builder::{TreeBuilder, TreeBuilderOpts, TreeSink, create_element},
};
use std::cell::{Cell, RefCell};

type Handle = <Document as TreeSink>::Handle;

struct SourceTags {
    tree: TreeBuilder<Handle, Document>,
    open: RefCell<Vec<LocalName>>,
    elements: Cell<usize>,
    balanced: Cell<bool>,
}

impl TokenSink for SourceTags {
    type Handle = Handle;

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<Handle> {
        if let TagToken(tag) = &token {
            match tag.kind {
                StartTag => {
                    self.elements.set(self.elements.get() + 1);
                    if !tag.self_closing && !is_void(&tag.name) {
                        self.open.borrow_mut().push(tag.name.clone());
                    }
                }
                EndTag => {
                    if self.open.borrow_mut().pop().as_ref() != Some(&tag.name) {
                        self.balanced.set(false);
                    }
                }
            }
        }
        self.tree.process_token(token, line)
    }

    fn end(&self) {
        self.tree.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.tree
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

fn is_void(name: &LocalName) -> bool {
    matches!(
        name.as_ref(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(super) fn parse(input: &str, scripting_enabled: bool) -> (Document, bool) {
    let sink = Document::fragment_sink();
    let context = create_element(
        &sink,
        QualName::new(None, ns!(html), local_name!("body")),
        Vec::new(),
    );
    let tree = TreeBuilder::new_for_fragment(
        sink,
        context,
        None,
        TreeBuilderOpts {
            scripting_enabled,
            ..Default::default()
        },
    );
    let tokenizer = Tokenizer::new(
        SourceTags {
            tree,
            open: RefCell::default(),
            elements: Cell::new(0),
            balanced: Cell::new(true),
        },
        TokenizerOpts::default(),
    );
    let buffer = BufferQueue::default();
    buffer.push_back(input.into());
    while !matches!(tokenizer.feed(&buffer), TokenizerResult::Done) {}
    tokenizer.end();

    let source = tokenizer.sink;
    let document = source.tree.sink.finish();
    // Optional end tags and implied table groups can go unreported by the
    // tree builder. Track them because serializing them changes source markup.
    let unrepaired = source.balanced.get()
        && source.open.into_inner().is_empty()
        && document.errors.borrow().is_empty()
        && document
            .html_root()
            .descendants_it()
            .filter(|node| node.is_element())
            .count()
            == source.elements.get();
    (document, unrepaired)
}

/// Restores the initial line feed that HTML parsing strips after `<pre>`,
/// `<listing>`, or `<textarea>` start tags when the parsed text still begins
/// with a line feed, so re-serializing the DOM does not drop blank lines.
///
/// ```
/// let doc = dom_query::Document::fragment("<pre>\n\nNotes</pre>");
/// oxshelf_core::entities::restore_initial_line_feeds(&doc);
/// assert_eq!(doc.html_root().inner_html().as_ref(), "<pre>\n\nNotes</pre>");
/// ```
pub fn restore_initial_line_feeds(document: &Document) {
    // HTML parsing consumes one initial line feed in these elements. Put it
    // back before serialization if the parsed text still starts with one.
    for node in document.select("pre, listing, textarea").nodes() {
        if node
            .first_child()
            .is_some_and(|child| child.is_text() && child.text().starts_with('\n'))
        {
            node.prepend_child(&document.tree.new_text("\n"));
        }
    }
}
