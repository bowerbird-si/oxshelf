//! Parse HTML fragments and track whether the tree reflects source markup without repairs.

use dom_query::{Document, NodeData, NodeRef};
use html5ever::{
    Attribute, LocalName, ParseOpts, QualName, TokenizerResult,
    buffer_queue::BufferQueue,
    local_name, ns,
    tendril::{StrTendril, TendrilSink},
    tokenizer::{EndTag, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts},
    tree_builder::{TreeBuilder, TreeBuilderOpts, TreeSink, create_element},
};
use laravel_rust_purifier::PurifierError::UnstableFragment;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
};

use super::{WikiShell, is_html_space};
use crate::DomainResult;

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

pub(super) fn restore_initial_line_feeds(document: &Document) {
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

#[derive(PartialEq)]
enum TreeEvent {
    Open(QualName, Vec<Attribute>),
    Close,
    Text(StrTendril),
    Comment(StrTendril),
    Doctype(String, String, String),
    Instruction(String, String),
}

pub(super) struct ExpectedTree {
    shells: Vec<TreeEvent>,
    children: Vec<TreeEvent>,
    valid: bool,
}

impl ExpectedTree {
    pub(super) fn piece(doc: &Document, chain: &[WikiShell], protected_bom: bool) -> Self {
        let mut parent = doc.html_root();
        let mut tree = Self {
            shells: Vec::new(),
            children: Vec::new(),
            valid: false,
        };
        for shell in chain {
            let mut children = parent
                .children_it(false)
                .filter(|child| !(child.is_text() && child.text().chars().all(is_html_space)));
            let Some(element) = children.next() else {
                return tree;
            };
            let Some(name) = element.qual_name_ref() else {
                return tree;
            };
            let local: &str = name.local.as_ref();
            if name.ns != ns!(html) || local != shell.name || children.next().is_some() {
                return tree;
            }
            tree.shells.push(open(element, name.clone()));
            parent = element;
        }
        tree.children = tree_events(parent);
        if protected_bom {
            let Some(TreeEvent::Text(text)) = tree.children.first_mut() else {
                return tree;
            };
            if !text.starts_with(' ') {
                return tree;
            }
            text.pop_front(1);
            if text.is_empty() {
                tree.children.remove(0);
            }
        }
        tree.valid = true;
        tree
    }

    pub(super) fn graft(&mut self, mut other: Self) {
        self.valid = self.valid && other.valid && self.shells == other.shells;
        if let (Some(TreeEvent::Text(tail)), Some(TreeEvent::Text(head))) =
            (self.children.last_mut(), other.children.first())
        {
            tail.push_tendril(head);
            self.children.extend(other.children.into_iter().skip(1));
        } else {
            self.children.append(&mut other.children);
        }
    }

    pub(super) fn close_shell(&mut self) {
        if let Some(shell) = self.shells.pop() {
            self.children.insert(0, shell);
            self.children.push(TreeEvent::Close);
        } else {
            self.valid = false;
        }
    }

    pub(super) fn deduplicate_ids(&mut self) {
        let mut ids = HashSet::new();
        for event in &mut self.children {
            if let TreeEvent::Open(_, attrs) = event {
                attrs.retain(|attr| {
                    attr.name.ns != ns!()
                        || attr.name.local != local_name!("id")
                        || ids.insert(attr.value.to_string())
                });
            }
        }
    }

    pub(super) fn verify(&self, html: &str) -> DomainResult<()> {
        if !self.valid || !self.shells.is_empty() {
            return Err(UnstableFragment.into());
        }
        // The assembled bytes must parse to the tree described by the accepted
        // pieces in the reader's context. The purifier is responsible for policy enforcement.
        let doc = reader_fragment(html);
        if tree_events(doc.html_root()) != self.children {
            return Err(UnstableFragment.into());
        }
        Ok(())
    }
}

pub(super) fn reader_fragment(html: &str) -> Document {
    // PageContent.vue sets innerHTML on a div with scripting enabled. Its input
    // is a string, so a leading U+FEFF is text. The server's body fragment
    // parser has the same insertion mode for the retained wiki elements.
    html5ever::parse_fragment(
        Document::fragment_sink(),
        ParseOpts {
            tokenizer: TokenizerOpts {
                discard_bom: false,
                ..Default::default()
            },
            tree_builder: TreeBuilderOpts {
                scripting_enabled: true,
                drop_doctype: true,
                ..Default::default()
            },
        },
        QualName::new(None, ns!(html), local_name!("div")),
        Vec::new(),
        true,
    )
    .one(html)
}

fn open(node: NodeRef<'_>, name: QualName) -> TreeEvent {
    let mut attrs = node.attrs();
    attrs.sort_unstable_by(|a, b| (&a.name.ns, &a.name.local).cmp(&(&b.name.ns, &b.name.local)));
    TreeEvent::Open(name, attrs)
}

fn tree_events(parent: NodeRef<'_>) -> Vec<TreeEvent> {
    let mut events = Vec::new();
    let mut pending: Vec<_> = parent.children_it(true).map(Some).collect();
    while let Some(node) = pending.pop() {
        let Some(node) = node else {
            events.push(TreeEvent::Close);
            continue;
        };
        if let Some(element) = node.element_ref() {
            events.push(open(node, element.name.clone()));
            pending.push(None);
            let parent = element
                .template_contents
                .map_or(node, |id| NodeRef::new(id, node.tree));
            pending.extend(parent.children_it(true).map(Some));
        } else {
            let event = node.query(|node| match &node.data {
                NodeData::Text { contents } => TreeEvent::Text(contents.as_ref().into()),
                NodeData::Comment { contents } => TreeEvent::Comment(contents.as_ref().into()),
                NodeData::Doctype {
                    name,
                    public_id,
                    system_id,
                } => TreeEvent::Doctype(name.to_string(), public_id.to_string(), system_id.to_string()),
                NodeData::ProcessingInstruction { target, contents } => {
                    TreeEvent::Instruction(target.to_string(), contents.to_string())
                }
                _ => unreachable!("fragment children are element, text, or markup nodes"),
            });
            if let Some(event) = event {
                events.push(event);
            }
        }
    }
    events
}
