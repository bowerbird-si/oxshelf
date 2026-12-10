import { Extension, Mark, Node, mergeAttributes, wrappingInputRule, textblockTypeInputRule } from '@tiptap/core';
import { undo, redo, history } from '@tiptap/pm/history';

const attrs = (defaults) => Object.fromEntries(Object.entries(defaults).map(([name, value]) => [
  name, { default: value, rendered: false },
]));
const id = { id: null };
const el = (tag, properties = {}, text) => {
  const node = document.createElement(tag);
  Object.assign(node, properties);
  if (text !== undefined) node.textContent = text;
  return node;
};

export function safeUrl(value, link = false) {
  if (typeof value !== 'string' || /[\s\\\x00-\x1f]/u.test(value)) return null;
  if (value.startsWith('/') && !value.startsWith('//')) return value;
  if (link && (value.startsWith('#') || /^mailto:.+$/u.test(value))) return value;
  if (!/^https?:\/\/[^/]/u.test(value)) return null;
  try {
    const url = new URL(value);
    return url.hostname && !url.username && !url.password ? value : null;
  } catch {
    return null;
  }
}

const node = (name, spec, tag, getAttrs = () => ({}), extra = {}) => Node.create({
  name, ...spec,
  ...(tag && {
    parseHTML: () => [{ tag, getAttrs }],
    renderHTML: ({ node: n, HTMLAttributes }) => {
      const props = {};
      if (n.attrs.id) props.id = n.attrs.id;
      const nameTag = name === 'heading' ? `h${n.attrs.level}` : tag.split('[')[0];
      if (name === 'orderedList' && n.attrs.start !== 1) props.start = n.attrs.start;
      if (name === 'tableCell' || name === 'tableHeader') {
        props.colspan = n.attrs.colspan;
        props.rowspan = n.attrs.rowspan;
      }
      return n.isLeaf ? [nameTag, mergeAttributes(HTMLAttributes, props)] : [nameTag, props, 0];
    },
  }),
  ...extra,
});
const getId = (e) => ({ id: e.getAttribute('id') });
const textBlock = (extra = {}) => ({ group: 'block', content: 'inline*', ...extra });
const block = (content) => ({ group: 'block', content });
const readSpan = (e) => ({
  colspan: Math.max(1, Math.min(64, Number(e.getAttribute('colspan')) || 1)),
  rowspan: Math.max(1, Math.min(64, Number(e.getAttribute('rowspan')) || 1)),
});
const control = (tag, props, label) => {
  const element = el(tag, props);
  element.setAttribute('aria-label', label);
  return element;
};

// Only our own controls can change node attributes. A node view reads the
// current node from update(), so surrounding transactions never restore stale attributes.
function view(make) {
  return () => ({ node: current, getPos, view: editorView, editor }) => {
    const apply = (patch) => {
      if (typeof getPos !== 'function') return;
      const pos = getPos();
      if (typeof pos !== 'number') return;
      const live = editorView.state.doc.nodeAt(pos);
      if (!live || live.type !== current.type) return;
      editorView.dispatch(editorView.state.tr.setNodeMarkup(pos, undefined, { ...live.attrs, ...patch }));
    };
    const { dom, contentDOM, sync, destroy } = make(current, apply, editor);
    return {
      dom, contentDOM, destroy,
      stopEvent: ({ target }) => !contentDOM?.contains(target),
      ignoreMutation: ({ target }) => !contentDOM?.contains(target),
      update(next) {
        if (next.type !== current.type) return false;
        current = next;
        sync(next.attrs);
        return true;
      },
    };
  };
}

function container(name, defaults, makeControl) {
  return node(name, block('block+'), `div[data-ox-${name}]`, getId, {
    addAttributes: () => attrs(defaults),
    renderHTML: () => ['div', { [`data-ox-${name}`]: '' }, 0],
    addNodeView: view((n, apply) => {
      const dom = el('div', { className: `ox-edit-${name}` });
      const header = el('div', { contentEditable: 'false' });
      const contentDOM = el('div');
      dom.append(header, contentDOM);
      const sync = makeControl(header, apply);
      sync(n.attrs);
      return { dom, contentDOM, sync };
    }),
  });
}

function inlineAtom(name, defaults, text) {
  return node(name, { group: 'inline', inline: true, atom: true, selectable: true }, null, undefined, {
    addAttributes: () => attrs(defaults),
    renderHTML: ({ node: n }) => ['span', { class: 'ox-edit-token' }, text(n.attrs)],
    renderText: ({ node: n }) => text(n.attrs),
  });
}

function imageAttrs(e) {
  const src = safeUrl(e.getAttribute('src'));
  return src ? { src, alt: e.getAttribute('alt'), title: e.getAttribute('title') } : false;
}

function image(name, inline) {
  return node(name, { group: inline ? 'inline' : 'block', inline, atom: true, draggable: true }, null, undefined, {
    addAttributes: () => attrs({ src: null, alt: null, title: null }),
    parseHTML: () => !inline ? [] : [{ tag: 'img[src]', getAttrs: imageAttrs }],
    renderHTML: ({ node: n }) => ['img', {
      src: safeUrl(n.attrs.src), alt: n.attrs.alt, title: n.attrs.title, loading: 'lazy',
    }],
  });
}

const mark = (name, tag, selector = tag, keys = []) => Mark.create({
  name,
  parseHTML: () => selector.split(',').map((item) => ({ tag: item })),
  renderHTML: () => [tag, 0],
  addKeyboardShortcuts() {
    return Object.fromEntries(keys.map((key) => [key, () => this.editor.commands.toggleMark(this.name)]));
  },
});

export function schemaExtensions(renderMermaid) {
  return [
    node('doc', { topNode: true, content: 'block*' }),
    node('text', { group: 'inline' }),
    node('paragraph', textBlock(), 'p', getId, { addAttributes: () => attrs(id) }),
    node('heading', textBlock({ defining: true }), null, undefined, {
      addAttributes: () => attrs({ ...id, level: 1 }),
      parseHTML: () => Array.from({ length: 6 }, (_, index) => ({
        tag: `h${index + 1}`, getAttrs: (e) => ({ ...getId(e), level: index + 1 }),
      })),
      renderHTML: ({ node: n }) => [`h${n.attrs.level}`, { id: n.attrs.id }, 0],
      addInputRules() {
        return [textblockTypeInputRule({ find: /^(#{1,6}) $/, type: this.type, getAttributes: (m) => ({ level: m[1].length }) })];
      },
    }),
    node('hardBreak', { group: 'inline', inline: true, selectable: false }, 'br', undefined, {
      addKeyboardShortcuts() {
        return { 'Shift-Enter': () => this.editor.commands.insertContent({ type: this.name }) };
      },
    }),
    node('horizontalRule', { group: 'block' }, 'hr'),
    node('blockquote', block('block+'), 'blockquote', getId, {
      addAttributes: () => attrs(id),
      addInputRules() { return [wrappingInputRule({ find: /^> $/, type: this.type })]; },
    }),
    node('codeBlock', { ...block('text*'), marks: '', code: true, defining: true }, 'pre',
      (e) => ({ ...getId(e), language: e.firstElementChild?.className.match(/^language-([\w+-]+)$/u)?.[1] }), {
        addAttributes: () => attrs({ ...id, language: null }),
        parseHTML: () => [{ tag: 'pre', preserveWhitespace: 'full', getAttrs: (e) => ({
          ...getId(e), language: e.firstElementChild?.className.match(/^language-([\w+-]+)$/u)?.[1],
        }) }],
        renderHTML: ({ node: n }) => ['pre', { id: n.attrs.id }, ['code', { class: n.attrs.language ? `language-${n.attrs.language}` : null }, 0]],
      }),
    node('bulletList', block('listItem+'), 'ul', getId, {
      addAttributes: () => attrs(id),
      addInputRules() { return [wrappingInputRule({ find: /^[-+*] $/, type: this.type })]; },
    }),
    node('orderedList', block('listItem+'), 'ol', (e) => ({ ...getId(e), start: Math.max(1, Number(e.start) || 1) }), {
      addAttributes: () => attrs({ ...id, start: 1 }),
      addInputRules() {
        return [wrappingInputRule({ find: /^(\d{1,9})\. $/, type: this.type, getAttributes: (m) => ({ start: Number(m[1]) || 1 }) })];
      },
    }),
    node('listItem', { content: 'block+', defining: true }, 'li', undefined, {
      addKeyboardShortcuts() {
        return {
          Enter: () => this.editor.commands.splitListItem(this.name),
          Tab: () => this.editor.commands.sinkListItem(this.name),
          'Shift-Tab': () => this.editor.commands.liftListItem(this.name),
        };
      },
    }),
    node('taskList', block('taskItem+'), 'ul[data-task-list]', getId, {
      addAttributes: () => attrs(id),
      parseHTML: () => [{ tag: 'ul[data-task-list]', priority: 60, getAttrs: getId }],
      renderHTML: ({ node: n }) => ['ul', { 'data-task-list': '', id: n.attrs.id }, 0],
    }),
    node('taskItem', { content: 'block+', defining: true }, null, undefined, {
      addAttributes: () => attrs({ checked: false }),
      parseHTML: () => [{ tag: 'li[data-task-item]', priority: 60, getAttrs: (e) => ({ checked: e.dataset.checked === 'true' }) }],
      renderHTML: ({ node: n }) => ['li', { 'data-task-item': '', 'data-checked': String(n.attrs.checked) }, ['div', 0]],
      addNodeView: view((n, apply) => {
        const dom = el('li', { className: 'ox-edit-task' });
        const contentDOM = el('div');
        const check = control('input', { type: 'checkbox', contentEditable: 'false', checked: n.attrs.checked }, 'Task complete');
        check.addEventListener('change', () => apply({ checked: check.checked }));
        dom.append(check, contentDOM);
        return { dom, contentDOM, sync: (a) => { check.checked = a.checked; } };
      }),
      addKeyboardShortcuts() { return { Enter: () => this.editor.commands.splitListItem(this.name) }; },
    }),
    node('table', block('tableRow+'), 'table', getId, {
      addAttributes: () => attrs(id),
      renderHTML: ({ node: n }) => ['table', { id: n.attrs.id }, ['tbody', 0]],
    }),
    node('tableRow', { content: '(tableHeader|tableCell)+' }, 'tr'),
    ...['tableHeader', 'tableCell'].map((name) => node(name, { content: 'block+', isolating: true },
      name === 'tableHeader' ? 'th' : 'td', readSpan, { addAttributes: () => attrs({ colspan: 1, rowspan: 1 }) })),
    image('image', true),
    // ProseMirror requires a type to be either inline or block. Schema v1
    // represents both with "image"; use an internal name and map at the edge.
    image('blockImage', false),
    inlineAtom('includeTag', { target: null }, ({ target }) => target || 'Include'),
    inlineAtom('wikilink', { target: null, label: null }, ({ target, label }) => label || `[[${target}]]`),
    inlineAtom('mention', { userId: null, label: null }, ({ label }) => `@${label}`),
    container('callout', { ...id, kind: 'info' }, (header, apply) => {
      const select = control('select', { className: 'select' }, 'Callout kind');
      select.append(...['info', 'success', 'warning', 'danger'].map((kind) => el('option', { value: kind }, kind)));
      select.addEventListener('change', () => apply({ kind: select.value }));
      header.append(select);
      return (a) => { select.value = a.kind; };
    }),
    container('details', { ...id, summary: '', open: false }, (header, apply) => {
      const title = control('input', { className: 'input', placeholder: 'Details summary' }, 'Details summary');
      const open = control('input', { type: 'checkbox' }, 'Expanded for readers');
      title.addEventListener('input', () => apply({ summary: title.value }));
      open.addEventListener('change', () => apply({ open: open.checked }));
      const label = el('label', {}, ' Expanded for readers');
      label.prepend(open);
      header.append(title, label);
      return (a) => {
        if (title.value !== a.summary) title.value = a.summary;
        open.checked = a.open;
      };
    }),
    node('drawing', { group: 'block', atom: true }, null, undefined, {
      addAttributes: () => attrs({ ...id, kind: 'excalidraw', src: null, alt: null, scene: null }),
      renderHTML: ({ node: n }) => ['div', { class: 'ox-edit-drawing' }, n.attrs.alt || 'Drawing'],
      addNodeView: view((n, apply) => {
        const dom = el('div', { className: 'ox-edit-drawing', contentEditable: 'false' });
        const label = el('strong');
        const preview = el('img', { loading: 'lazy' });
        const source = control('input', { className: 'input', placeholder: 'Preview image URL' }, 'Drawing preview image URL');
        source.addEventListener('change', () => apply({ src: safeUrl(source.value) }));
        dom.append(label, source, preview);
        const sync = (a) => {
          label.textContent = a.alt || (a.kind === 'drawio' ? 'Draw.io drawing' : 'Excalidraw drawing');
          const url = safeUrl(a.src);
          source.value = a.src ?? '';
          preview.hidden = !url;
          if (url && preview.getAttribute('src') !== url) preview.src = url;
          if (!url) preview.removeAttribute('src');
          preview.alt = a.alt ?? '';
        };
        sync(n.attrs);
        return { dom, sync };
      }),
    }),
    node('mermaid', { group: 'block', atom: true, isolating: true }, null, undefined, {
      addAttributes: () => attrs({ code: '' }),
      renderHTML: ({ node: n }) => ['pre', { class: 'ox-mermaid' }, ['code', {}, n.attrs.code]],
      addNodeView: view((n, apply) => {
        const dom = el('div', { className: 'ox-edit-mermaid', contentEditable: 'false' });
        const input = control('textarea', { className: 'textarea', rows: 4 }, 'Mermaid source');
        const preview = el('div', { className: 'ox-mermaid-output' });
        const status = el('small', { role: 'status' });
        let generation = 0;
        let timer;
        const sync = ({ code }) => {
          if (input.value !== code) input.value = code;
          clearTimeout(timer);
          const version = ++generation;
          timer = setTimeout(async () => {
            try {
              const svg = await renderMermaid(code);
              if (version === generation) {
                preview.replaceChildren(svg);
                status.textContent = '';
              }
            } catch {
              if (version === generation) {
                preview.replaceChildren();
                status.textContent = 'Diagram preview unavailable. Check the Mermaid source.';
              }
            }
          }, 300);
        };
        input.addEventListener('input', () => apply({ code: input.value }));
        dom.append(input, preview, status);
        sync(n.attrs);
        return { dom, sync, destroy: () => { ++generation; clearTimeout(timer); } };
      }),
    }),
    mark('bold', 'strong', 'strong,b', ['Mod-b']),
    mark('italic', 'em', 'em,i', ['Mod-i']),
    mark('strike', 's', 's,del,strike'),
    mark('code', 'code'),
    mark('underline', 'u', 'u', ['Mod-u']),
    Mark.create({
      name: 'link',
      inclusive: false,
      addAttributes: () => attrs({ href: null, title: null, target: null }),
      parseHTML: () => [{ tag: 'a[href]', getAttrs: (e) => ({
        href: safeUrl(e.getAttribute('href'), true), title: e.getAttribute('title'),
        target: ['_blank', '_self'].includes(e.target) ? e.target : null,
      }) }].map((rule) => ({ ...rule, getAttrs: (e) => safeUrl(e.getAttribute('href'), true) ? rule.getAttrs(e) : false })),
      renderHTML: ({ mark: m }) => ['a', { ...m.attrs, href: safeUrl(m.attrs.href, true), rel: 'noopener noreferrer' }, 0],
    }),
    Extension.create({
      name: 'oxHistory',
      addProseMirrorPlugins: () => [history()],
      addKeyboardShortcuts() {
        const run = (command) => () => command(this.editor.state, this.editor.view.dispatch);
        return { 'Mod-z': run(undo), 'Mod-Shift-z': run(redo), 'Mod-y': run(redo) };
      },
    }),
  ];
}

export function toEditor(value, parent) {
  const type = value.type === 'image' && !['paragraph', 'heading'].includes(parent) ? 'blockImage' : value.type;
  return { ...value, type, ...(value.content && { content: value.content.map((child) => toEditor(child, type)) }) };
}

export function toWire({ type, attrs: attributes, content, marks, text }, parentType) {
  // getJSON includes nullable ProseMirror defaults, which are not schema-v1
  // attributes. Keep legitimate falsy values such as checked=false and userId=0,
  // while omitting unit defaults (start=1, colspan=1, rowspan=1) so untouched
  // legacy lists and tables publish as no-ops.
  const wireType = type === 'blockImage' ? 'image' : type;
  const filtered = Object.fromEntries(Object.entries(attributes ?? {}).filter(([key, value]) =>
    value != null
    && !['colwidth'].includes(key)
    && !(value === '' && ['id', 'language'].includes(key))
    && !(wireType === 'orderedList' && key === 'start' && value === 1)
    && !((wireType === 'tableCell' || wireType === 'tableHeader') && (key === 'colspan' || key === 'rowspan') && value === 1)
  ));
  const allowMarks = wireType === 'text' && parentType !== 'codeBlock';
  return {
    type: wireType,
    ...(Object.keys(filtered).length && { attrs: filtered }),
    ...(content?.length && { content: content.map((child) => toWire(child, wireType)) }),
    ...(allowMarks && marks?.length && { marks: marks.map((m) => toWire(m, wireType)) }),
    ...(text !== undefined && { text }),
  };
}
