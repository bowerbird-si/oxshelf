use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
};

use html5ever::{
    Attribute, LocalName, Namespace, QualName, TokenizerResult,
    buffer_queue::BufferQueue,
    interface::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink},
    local_name, ns,
    tendril::StrTendril,
    tokenizer::{Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts},
    tree_builder::{TreeBuilder, TreeBuilderOpts, create_element},
};

use super::validate::{MAX_BYTES, MAX_DEPTH, MAX_NODES};

pub(super) type NodeId = usize;

const DOCUMENT: NodeId = 0;
const SENTINEL: NodeId = 1;
const DUMMY_BASE: NodeId = 1 << 30;
const MAX_DOM_NODES: usize = MAX_NODES + 16;
const MAX_ARENA_BYTES: usize = 2 * MAX_BYTES;
const MAX_PENDING_CHAR_TOKENS: usize = MAX_DOM_NODES;
const MAX_PENDING_CHAR_BYTES: usize = MAX_BYTES;
const PENDING_TOKEN_OVERHEAD: usize = std::mem::size_of::<StrTendril>() + 16;
const CHUNK_BYTES: usize = 4096;
const ENTITY_MARKER: char = '\u{FDD0}';
const ESCAPED_ENTITY_MARKER: &str = "\u{FDD0}\u{FDD0}";

fn for_each_marked_segment(raw: &str, mut f: impl FnMut(&str, bool)) {
    if !raw.contains(ENTITY_MARKER) {
        f(raw, false);
        return;
    }
    let mut literal_start = 0usize;
    let mut iter = raw.char_indices();
    while let Some((idx, ch)) = iter.next() {
        if ch != ENTITY_MARKER {
            continue;
        }
        if idx > literal_start {
            f(&raw[literal_start..idx], false);
        }
        if let Some((next_idx, next_ch)) = iter.next() {
            let end = next_idx + next_ch.len_utf8();
            if next_ch == ENTITY_MARKER {
                f(&raw[next_idx..end], false);
            } else {
                f(&raw[next_idx..end], true);
            }
            literal_start = end;
        } else {
            literal_start = idx + ch.len_utf8();
        }
    }
    if literal_start < raw.len() {
        f(&raw[literal_start..], false);
    }
}

#[derive(Debug)]
pub(super) struct ElemNameRef(QualName);

impl ElemName for ElemNameRef {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

pub(super) enum NodeKind {
    Document,
    Element {
        name: QualName,
        attrs: Vec<(String, bool, String)>,
        template_contents: Option<NodeId>,
        mathml_integration: bool,
    },
    Text {
        text: String,
        from_entity: bool,
    },
    Comment,
    Other,
}

pub(super) struct DomNode {
    pub(super) parent: Option<NodeId>,
    pub(super) children: Vec<NodeId>,
    pub(super) kind: NodeKind,
}

pub(super) struct DomArena {
    nodes: Vec<DomNode>,
    bytes: usize,
    next_dummy: NodeId,
}

impl DomArena {
    fn new() -> Self {
        Self {
            nodes: vec![
                DomNode {
                    parent: None,
                    children: Vec::new(),
                    kind: NodeKind::Document,
                },
                DomNode {
                    parent: None,
                    children: Vec::new(),
                    kind: NodeKind::Element {
                        name: QualName::new(None, ns!(html), local_name!("div")),
                        attrs: Vec::new(),
                        template_contents: None,
                        mathml_integration: false,
                    },
                },
            ],
            bytes: 0,
            next_dummy: DUMMY_BASE,
        }
    }

    fn alloc(&mut self, kind: NodeKind, exceeded: &Cell<bool>) -> NodeId {
        if exceeded.get() || self.nodes.len() >= MAX_DOM_NODES {
            exceeded.set(true);
            let dummy = self.next_dummy;
            self.next_dummy = self.next_dummy.saturating_add(1);
            return dummy;
        }
        let id = self.nodes.len();
        self.nodes.push(DomNode {
            parent: None,
            children: Vec::new(),
            kind,
        });
        id
    }

    fn charge_bytes(&mut self, amount: usize, exceeded: &Cell<bool>) -> bool {
        self.bytes = self.bytes.saturating_add(amount);
        if self.bytes > MAX_ARENA_BYTES {
            exceeded.set(true);
            false
        } else {
            true
        }
    }

    fn is_live(&self, id: NodeId) -> bool {
        id < self.nodes.len() && id != SENTINEL
    }

    pub(super) fn root_element(&self) -> Option<NodeId> {
        self.nodes[DOCUMENT]
            .children
            .iter()
            .copied()
            .find(|&id| self.is_element(id))
    }

    pub(super) fn node(&self, id: NodeId) -> &DomNode {
        &self.nodes[id]
    }

    pub(super) fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub(super) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    pub(super) fn is_text(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, NodeKind::Text { .. })
    }

    pub(super) fn is_entity_text(&self, id: NodeId) -> bool {
        matches!(
            self.nodes[id].kind,
            NodeKind::Text {
                from_entity: true,
                ..
            }
        )
    }

    pub(super) fn is_comment(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, NodeKind::Comment)
    }

    pub(super) fn is_element(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, NodeKind::Element { .. })
    }

    pub(super) fn node_name(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Element { name, .. } => Some(name.local.as_ref()),
            _ => None,
        }
    }

    pub(super) fn text_slice(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Text { text, .. } => Some(text.as_str()),
            _ => None,
        }
    }

    pub(super) fn is_ascii_empty(&self, id: NodeId) -> bool {
        self.text_slice(id)
            .is_some_and(|text| text.trim_ascii().is_empty())
    }

    pub(super) fn attrs(&self, id: NodeId) -> &[(String, bool, String)] {
        match &self.nodes[id].kind {
            NodeKind::Element { attrs, .. } => attrs.as_slice(),
            _ => &[],
        }
    }

    pub(super) fn attr(&self, id: NodeId, key: &str) -> Option<&str> {
        self.attrs(id)
            .iter()
            .find_map(|(k, has_ns, v)| (!*has_ns && k == key).then_some(v.as_str()))
    }

    pub(super) fn has_attr(&self, id: NodeId, key: &str) -> bool {
        self.attr(id, key).is_some()
    }

    pub(super) fn class(&self, id: NodeId) -> Option<&str> {
        self.attr(id, "class")
    }

    pub(super) fn first_element_child(&self, id: NodeId) -> Option<NodeId> {
        self.children(id)
            .iter()
            .copied()
            .find(|&child| self.is_element(child))
    }

    pub(super) fn collect_text_into(&self, id: NodeId, out: &mut String) {
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            match &self.nodes[cur].kind {
                NodeKind::Text { text, .. } => out.push_str(text),
                NodeKind::Element { .. } | NodeKind::Document => {
                    for &child in self.nodes[cur].children.iter().rev() {
                        stack.push(child);
                    }
                }
                NodeKind::Comment | NodeKind::Other => {}
            }
        }
    }

    pub(super) fn descendant_text_slices(&self, id: NodeId) -> Vec<&str> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            match &self.nodes[cur].kind {
                NodeKind::Text { text, .. } => out.push(text.as_str()),
                NodeKind::Element { .. } | NodeKind::Document => {
                    for &child in self.nodes[cur].children.iter().rev() {
                        stack.push(child);
                    }
                }
                NodeKind::Comment | NodeKind::Other => {}
            }
        }
        out
    }

    pub(super) fn fits(&self, root: NodeId) -> bool {
        let mut budget = 0usize;
        let mut stack = vec![(root, 0usize)];
        while let Some((id, depth)) = stack.pop() {
            budget += 1;
            if depth > MAX_DEPTH || budget > MAX_NODES {
                return false;
            }
            for &child in self.nodes[id].children.iter().rev() {
                stack.push((child, depth + 1));
            }
        }
        true
    }

    /// Collects legacy `PageIncludeParser` include tags as they would appear on
    /// the original unguarded DOM (concatenating adjacent `Text` siblings across
    /// entity-provenance splits and internal Markdown escape tags).
    pub(super) fn active_include_tags(&self, root: NodeId, escape_tag: Option<&str>) -> Vec<String> {
        fn walk(arena: &DomArena, parent: NodeId, escape_tag: Option<&str>, found: &mut Vec<String>) {
            let mut run = String::new();
            for &child in arena.children(parent) {
                match &arena.node(child).kind {
                    NodeKind::Text { text, .. } => run.push_str(text),
                    NodeKind::Element { name, .. } if escape_tag.is_some_and(|tag| &*name.local == tag) => {
                        arena.collect_text_into(child, &mut run);
                    }
                    NodeKind::Element { .. } => {
                        if !run.is_empty() {
                            crate::references::push_active_include_tags(&run, found);
                            run.clear();
                        }
                        walk(arena, child, escape_tag, found);
                    }
                    NodeKind::Comment | NodeKind::Other | NodeKind::Document => {}
                }
            }
            if !run.is_empty() {
                crate::references::push_active_include_tags(&run, found);
            }
        }

        let mut found = Vec::new();
        walk(self, root, escape_tag, &mut found);
        found
    }

    #[cfg(test)]
    pub(super) fn allocated_nodes(&self) -> usize {
        self.nodes.len()
    }
}

struct BoundedDomSink {
    arena: RefCell<DomArena>,
    exceeded: Rc<Cell<bool>>,
    pending_char_tokens: Rc<Cell<usize>>,
    pending_char_bytes: Rc<Cell<usize>>,
}

impl BoundedDomSink {
    fn detach(&self, arena: &mut DomArena, child: NodeId) {
        if !arena.is_live(child) {
            return;
        }
        if let Some(old_parent) = arena.nodes[child].parent.take()
            && arena.is_live(old_parent)
            && let Some(pos) = arena.nodes[old_parent].children.iter().position(|&c| c == child)
        {
            arena.nodes[old_parent].children.remove(pos);
        }
    }

    fn append_text(&self, arena: &mut DomArena, parent: NodeId, raw: &str) {
        self.pending_char_tokens.set(0);
        self.pending_char_bytes.set(0);
        if self.exceeded.get() || !arena.is_live(parent) {
            return;
        }
        for_each_marked_segment(raw, |text, from_entity| {
            if self.exceeded.get() || !arena.charge_bytes(text.len(), &self.exceeded) {
                return;
            }
            if let Some(&last_id) = arena.nodes[parent].children.last()
                && let NodeKind::Text {
                    text: ref mut existing,
                    from_entity: prev_entity,
                } = arena.nodes[last_id].kind
                && prev_entity == from_entity
            {
                existing.push_str(text);
                return;
            }
            let id = arena.alloc(
                NodeKind::Text {
                    text: text.to_owned(),
                    from_entity,
                },
                &self.exceeded,
            );
            if arena.is_live(id) {
                arena.nodes[id].parent = Some(parent);
                arena.nodes[parent].children.push(id);
            }
        });
    }
}

impl TreeSink for BoundedDomSink {
    type Handle = NodeId;
    type Output = Result<DomArena, ()>;
    type ElemName<'a>
        = ElemNameRef
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        if self.exceeded.get() {
            Err(())
        } else {
            Ok(self.arena.into_inner())
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        DOCUMENT
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> ElemNameRef {
        let arena = self.arena.borrow();
        if let Some(node) = arena.nodes.get(*target)
            && let NodeKind::Element { name, .. } = &node.kind
        {
            return ElemNameRef(name.clone());
        }
        ElemNameRef(QualName::new(None, ns!(html), local_name!("div")))
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let mut arena = self.arena.borrow_mut();
        if self.exceeded.get() {
            return arena.alloc(NodeKind::Other, &self.exceeded);
        }
        let attr_bytes: usize = attrs.iter().map(|a| a.name.local.len() + a.value.len()).sum();
        if !arena.charge_bytes(attr_bytes, &self.exceeded) {
            return arena.alloc(NodeKind::Other, &self.exceeded);
        }
        let stored_attrs = attrs
            .into_iter()
            .map(|a| {
                (
                    a.name.local.to_string(),
                    !a.name.ns.is_empty(),
                    a.value.to_string(),
                )
            })
            .collect();
        let template_contents = if flags.template {
            Some(arena.alloc(NodeKind::Document, &self.exceeded))
        } else {
            None
        };
        arena.alloc(
            NodeKind::Element {
                name,
                attrs: stored_attrs,
                template_contents,
                mathml_integration: flags.mathml_annotation_xml_integration_point,
            },
            &self.exceeded,
        )
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        let mut arena = self.arena.borrow_mut();
        arena.alloc(NodeKind::Comment, &self.exceeded)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        let mut arena = self.arena.borrow_mut();
        arena.alloc(NodeKind::Other, &self.exceeded)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut arena = self.arena.borrow_mut();
        match child {
            NodeOrText::AppendText(text) => self.append_text(&mut arena, *parent, &text),
            NodeOrText::AppendNode(node) => {
                if self.exceeded.get() || !arena.is_live(*parent) || !arena.is_live(node) {
                    return;
                }
                self.detach(&mut arena, node);
                arena.nodes[node].parent = Some(*parent);
                arena.nodes[*parent].children.push(node);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = {
            let arena = self.arena.borrow();
            arena.is_live(*element) && arena.nodes[*element].parent.is_some()
        };
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {
        let mut arena = self.arena.borrow_mut();
        let id = arena.alloc(NodeKind::Other, &self.exceeded);
        if arena.is_live(id) {
            arena.nodes[id].parent = Some(DOCUMENT);
            arena.nodes[DOCUMENT].children.push(id);
        }
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        let mut arena = self.arena.borrow_mut();
        if let Some(node) = arena.nodes.get(*target)
            && let NodeKind::Element {
                template_contents: Some(id),
                ..
            } = node.kind
        {
            return id;
        }
        arena.alloc(NodeKind::Other, &self.exceeded)
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut arena = self.arena.borrow_mut();
        if self.exceeded.get() || !arena.is_live(*sibling) {
            return;
        }
        let Some(parent) = arena.nodes[*sibling].parent else {
            return;
        };
        if !arena.is_live(parent) {
            return;
        }
        match new_node {
            NodeOrText::AppendText(raw) => {
                self.pending_char_tokens.set(0);
                self.pending_char_bytes.set(0);
                for_each_marked_segment(&raw, |text, from_entity| {
                    if self.exceeded.get() || !arena.charge_bytes(text.len(), &self.exceeded) {
                        return;
                    }
                    let Some(pos) = arena.nodes[parent].children.iter().position(|&c| c == *sibling) else {
                        return;
                    };
                    if pos > 0 {
                        let prev_id = arena.nodes[parent].children[pos - 1];
                        if let NodeKind::Text {
                            text: ref mut existing,
                            from_entity: prev_entity,
                        } = arena.nodes[prev_id].kind
                            && prev_entity == from_entity
                        {
                            existing.push_str(text);
                            return;
                        }
                    }
                    let id = arena.alloc(
                        NodeKind::Text {
                            text: text.to_owned(),
                            from_entity,
                        },
                        &self.exceeded,
                    );
                    if arena.is_live(id) {
                        arena.nodes[id].parent = Some(parent);
                        arena.nodes[parent].children.insert(pos, id);
                    }
                });
            }
            NodeOrText::AppendNode(node) => {
                if !arena.is_live(node) || node == *sibling {
                    return;
                }
                self.detach(&mut arena, node);
                if let Some(pos) = arena.nodes[parent].children.iter().position(|&c| c == *sibling) {
                    arena.nodes[node].parent = Some(parent);
                    arena.nodes[parent].children.insert(pos, node);
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut arena = self.arena.borrow_mut();
        if self.exceeded.get() || !arena.is_live(*target) {
            return;
        }
        let attr_bytes: usize = attrs.iter().map(|a| a.name.local.len() + a.value.len()).sum();
        if !arena.charge_bytes(attr_bytes, &self.exceeded) {
            return;
        }
        if let NodeKind::Element {
            attrs: ref mut existing,
            ..
        } = arena.nodes[*target].kind
        {
            for attr in attrs {
                let key = attr.name.local.to_string();
                let has_ns = !attr.name.ns.is_empty();
                if !existing.iter().any(|(k, ns, _)| k == &key && *ns == has_ns) {
                    existing.push((key, has_ns, attr.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        let mut arena = self.arena.borrow_mut();
        if self.exceeded.get() {
            return;
        }
        self.detach(&mut arena, *target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut arena = self.arena.borrow_mut();
        if self.exceeded.get() || !arena.is_live(*node) || !arena.is_live(*new_parent) || node == new_parent {
            return;
        }
        let moved = std::mem::take(&mut arena.nodes[*node].children);
        for child in moved {
            if !arena.is_live(child) {
                continue;
            }
            if let NodeKind::Text {
                text: ref moved_text,
                from_entity: moved_entity,
            } = arena.nodes[child].kind
                && let Some(&last_id) = arena.nodes[*new_parent].children.last()
                && let NodeKind::Text {
                    from_entity: prev_entity,
                    ..
                } = arena.nodes[last_id].kind
                && prev_entity == moved_entity
            {
                let moved_text = moved_text.clone();
                if let NodeKind::Text {
                    text: ref mut existing,
                    ..
                } = arena.nodes[last_id].kind
                {
                    existing.push_str(&moved_text);
                }
                arena.nodes[child].parent = None;
                continue;
            }
            arena.nodes[child].parent = Some(*new_parent);
            arena.nodes[*new_parent].children.push(child);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &NodeId) -> bool {
        let arena = self.arena.borrow();
        matches!(
            arena.nodes.get(*handle).map(|n| &n.kind),
            Some(NodeKind::Element {
                mathml_integration: true,
                ..
            })
        )
    }
}

struct AbortingTokenSink<TB> {
    inner: TB,
    exceeded: Rc<Cell<bool>>,
    pending_entity: Rc<Cell<Option<char>>>,
    pending_char_tokens: Rc<Cell<usize>>,
    pending_char_bytes: Rc<Cell<usize>>,
    forwarded_text_bytes: Cell<usize>,
}

impl<TB: TokenSink> TokenSink for AbortingTokenSink<TB> {
    type Handle = TB::Handle;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<Self::Handle> {
        if self.exceeded.get() {
            return TokenSinkResult::Continue;
        }
        let token = match token {
            Token::CharacterTokens(text) => {
                let marked = match self.pending_entity.take() {
                    Some(ch) if text.len() == ch.len_utf8() && text.starts_with(ch) => {
                        let mut buf = String::with_capacity(ENTITY_MARKER.len_utf8() + ch.len_utf8());
                        buf.push(ENTITY_MARKER);
                        buf.push(ch);
                        StrTendril::from(buf)
                    }
                    _ if text.contains(ENTITY_MARKER) => {
                        if self.pending_char_bytes.get().saturating_add(text.len()) > MAX_PENDING_CHAR_BYTES
                            || self.forwarded_text_bytes.get().saturating_add(text.len()) > MAX_ARENA_BYTES
                        {
                            self.exceeded.set(true);
                            return TokenSinkResult::Continue;
                        }
                        StrTendril::from(text.replace(ENTITY_MARKER, ESCAPED_ENTITY_MARKER))
                    }
                    _ => text,
                };
                let next_tokens = self.pending_char_tokens.get().saturating_add(1);
                let next_pending_bytes = self
                    .pending_char_bytes
                    .get()
                    .saturating_add(marked.len())
                    .saturating_add(PENDING_TOKEN_OVERHEAD);
                let next_forwarded_bytes = self.forwarded_text_bytes.get().saturating_add(marked.len());
                if next_tokens > MAX_PENDING_CHAR_TOKENS
                    || next_pending_bytes > MAX_PENDING_CHAR_BYTES
                    || next_forwarded_bytes > MAX_ARENA_BYTES
                {
                    self.exceeded.set(true);
                    return TokenSinkResult::Continue;
                }
                self.pending_char_tokens.set(next_tokens);
                self.pending_char_bytes.set(next_pending_bytes);
                self.forwarded_text_bytes.set(next_forwarded_bytes);
                Token::CharacterTokens(marked)
            }
            Token::DoctypeToken(_) | Token::NullCharacterToken => {
                self.pending_entity.set(None);
                token
            }
            Token::ParseError(_) => token,
            Token::TagToken(_) | Token::CommentToken(_) | Token::EOFToken => {
                self.pending_entity.set(None);
                self.pending_char_tokens.set(0);
                self.pending_char_bytes.set(0);
                token
            }
        };
        self.inner.process_token(token, line_number)
    }

    fn end(&self) {
        if !self.exceeded.get() {
            self.inner.end();
        }
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        if self.exceeded.get() {
            return false;
        }
        self.inner
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

fn decode_symbol_entity(bytes: &[u8]) -> Option<(usize, char)> {
    if bytes.first() != Some(&b'&') {
        return None;
    }
    for &(name, ch) in &[
        (b"&lsqb;" as &[u8], '['),
        (b"&lbrack;", '['),
        (b"&rsqb;", ']'),
        (b"&rbrack;", ']'),
        (b"&lcub;", '{'),
        (b"&lbrace;", '{'),
        (b"&rcub;", '}'),
        (b"&rbrace;", '}'),
    ] {
        if bytes.starts_with(name) {
            return Some((name.len(), ch));
        }
    }
    if bytes.get(1) != Some(&b'#') {
        return None;
    }
    let (radix, mut j) = match bytes.get(2) {
        Some(b'x' | b'X') => (16u32, 3usize),
        _ => (10u32, 2usize),
    };
    let start_digits = j;
    let mut value: u32 = 0;
    while j < bytes.len() {
        let d = match bytes[j] {
            b'0'..=b'9' => u32::from(bytes[j] - b'0'),
            b'a'..=b'f' if radix == 16 => u32::from(bytes[j] - b'a') + 10,
            b'A'..=b'F' if radix == 16 => u32::from(bytes[j] - b'A') + 10,
            _ => break,
        };
        value = value.saturating_mul(radix).saturating_add(d);
        j += 1;
    }
    if j == start_digits {
        return None;
    }
    if bytes.get(j) == Some(&b';') {
        j += 1;
    }
    let ch = match value {
        91 => '[',
        93 => ']',
        123 => '{',
        125 => '}',
        _ => return None,
    };
    Some((j, ch))
}

fn feed_chunk<S: TokenSink>(
    tokenizer: &Tokenizer<S>,
    input: &BufferQueue,
    exceeded: &Cell<bool>,
    slice: &str,
) -> Result<(), ()> {
    let mut rest = slice;
    while !rest.is_empty() {
        let end = rest.floor_char_boundary(rest.len().min(CHUNK_BYTES));
        input.push_back(StrTendril::from(&rest[..end]));
        loop {
            if exceeded.get() {
                return Err(());
            }
            if matches!(tokenizer.feed(input), TokenizerResult::Done) {
                break;
            }
        }
        if exceeded.get() {
            return Err(());
        }
        rest = &rest[end..];
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct ParseBudgetStats {
    pub(super) allocated_nodes: usize,
    pub(super) pending_char_tokens: usize,
    pub(super) pending_char_bytes: usize,
    pub(super) forwarded_text_bytes: usize,
}

/// Parses an HTML fragment with `html5ever`, enforcing `MAX_NODES` and byte
/// budgets *during* tree construction and preserving exact character-reference
/// provenance for `[`, `]`, `{`, and `}` through the real HTML5 tokenizer and
/// tree builder.
pub(super) fn parse_bounded_fragment(html: &str) -> Result<DomArena, ()> {
    parse_bounded_fragment_inner(html).0
}

#[cfg(test)]
pub(super) fn parse_bounded_fragment_with_stats(html: &str) -> (Result<DomArena, ()>, ParseBudgetStats) {
    parse_bounded_fragment_inner(html)
}

fn parse_bounded_fragment_inner(html: &str) -> (Result<DomArena, ()>, ParseBudgetStats) {
    let exceeded = Rc::new(Cell::new(false));
    let pending_entity = Rc::new(Cell::new(None));
    let pending_char_tokens = Rc::new(Cell::new(0usize));
    let pending_char_bytes = Rc::new(Cell::new(0usize));
    let sink = BoundedDomSink {
        arena: RefCell::new(DomArena::new()),
        exceeded: Rc::clone(&exceeded),
        pending_char_tokens: Rc::clone(&pending_char_tokens),
        pending_char_bytes: Rc::clone(&pending_char_bytes),
    };
    let context_elem = create_element(
        &sink,
        QualName::new(None, ns!(html), local_name!("body")),
        Vec::new(),
    );
    let tree_builder = TreeBuilder::new_for_fragment(sink, context_elem, None, TreeBuilderOpts::default());
    let initial_state = tree_builder.tokenizer_state_for_context_elem(false);
    let token_sink = AbortingTokenSink {
        inner: tree_builder,
        exceeded: Rc::clone(&exceeded),
        pending_entity: Rc::clone(&pending_entity),
        pending_char_tokens: Rc::clone(&pending_char_tokens),
        pending_char_bytes: Rc::clone(&pending_char_bytes),
        forwarded_text_bytes: Cell::new(0),
    };
    let tokenizer = Tokenizer::new(
        token_sink,
        TokenizerOpts {
            initial_state: Some(initial_state),
            ..TokenizerOpts::default()
        },
    );
    let input = BufferQueue::default();

    let mut aborted = false;
    let bytes = html.as_bytes();
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((len, ch)) = decode_symbol_entity(&bytes[i..])
        {
            if i > last && feed_chunk(&tokenizer, &input, &exceeded, &html[last..i]).is_err() {
                aborted = true;
                break;
            }
            let entity = &html[i..i + len];
            // Feed `&` first so any pending `<` (TagOpen) or preceding character
            // reference flushes under its own state before this reference starts.
            if feed_chunk(&tokenizer, &input, &exceeded, "&").is_err() {
                aborted = true;
                break;
            }
            pending_entity.set(Some(ch));
            if feed_chunk(&tokenizer, &input, &exceeded, &entity[1..]).is_err() {
                aborted = true;
                break;
            }
            i += len;
            last = i;
            continue;
        }
        i += 1;
    }
    if !aborted && last < html.len() && feed_chunk(&tokenizer, &input, &exceeded, &html[last..]).is_err() {
        aborted = true;
    }
    if !aborted && !exceeded.get() {
        tokenizer.end();
    }
    let stats = ParseBudgetStats {
        allocated_nodes: tokenizer.sink.inner.sink.arena.borrow().nodes.len(),
        pending_char_tokens: pending_char_tokens.get(),
        pending_char_bytes: pending_char_bytes.get(),
        forwarded_text_bytes: tokenizer.sink.forwarded_text_bytes.get(),
    };
    let result = if aborted || exceeded.get() {
        Err(())
    } else {
        tokenizer.sink.inner.sink.finish()
    };
    (result, stats)
}
