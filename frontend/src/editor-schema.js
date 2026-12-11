import { Extension, Mark, Node, mergeAttributes, wrappingInputRule, textblockTypeInputRule } from '@tiptap/core';
import { undo, redo, history } from '@tiptap/pm/history';
import { DOMSerializer } from '@tiptap/pm/model';
import { Plugin } from '@tiptap/pm/state';

const MAX_TEXT_NODE_BYTES = 128 * 1024;
const MAX_MERMAID_BYTES = 64 * 1024;
const utf8Encoder = new TextEncoder();
const utf8ByteSize = (text) => utf8Encoder.encode(text).length;
const safeAttrString = (value, limit = 4096) => (
  typeof value === 'string' && !value.includes('\0') && utf8ByteSize(value) <= limit ? value : null
);

function utf8ByteLength(ch) {
  const cp = ch.codePointAt(0);
  if (cp <= 0x7f) return 1;
  if (cp <= 0x7ff) return 2;
  if (cp <= 0xffff) return 3;
  return 4;
}

function splitUtf8Text(text, limit = MAX_TEXT_NODE_BYTES) {
  if (text.length * 3 <= limit) return [text];
  const chunks = [];
  let chunk = '';
  let bytes = 0;
  for (const ch of text) {
    const size = utf8ByteLength(ch);
    if (bytes + size > limit && chunk) {
      chunks.push(chunk);
      chunk = ch;
      bytes = size;
    } else {
      chunk += ch;
      bytes += size;
    }
  }
  if (chunk) chunks.push(chunk);
  return chunks;
}

export class RawJson {
  constructor(raw) {
    this.raw = raw;
  }
}

export function stringifyLosslessJson(value) {
  if (value instanceof RawJson) return value.raw;
  if (Array.isArray(value)) {
    return `[${value.map((item) => (item === undefined || typeof item === 'function' || typeof item === 'symbol'
      ? 'null' : stringifyLosslessJson(item))).join(',')}]`;
  }
  if (value && typeof value === 'object') {
    const entries = [];
    for (const [key, entry] of Object.entries(value)) {
      if (entry !== undefined && typeof entry !== 'function' && typeof entry !== 'symbol') {
        entries.push(`${JSON.stringify(key)}:${stringifyLosslessJson(entry)}`);
      }
    }
    return `{${entries.join(',')}}`;
  }
  return JSON.stringify(value);
}

export function parseLosslessJson(text) {
  const parsed = JSON.parse(text);
  if (!text.includes('"drawing"') || !text.includes('"scene"')) return parsed;
  const len = text.length;
  let pos = 0;
  const sceneRanges = new WeakMap();
  const skipWs = () => {
    while (pos < len) {
      const code = text.charCodeAt(pos);
      if (code === 32 || code === 9 || code === 10 || code === 13) pos += 1;
      else break;
    }
  };
  const scanString = () => {
    pos += 1;
    while (pos < len) {
      const code = text.charCodeAt(pos);
      if (code === 92) pos += 2;
      else if (code === 34) { pos += 1; return; }
      else pos += 1;
    }
  };
  const skipValue = () => {
    skipWs();
    const ch = text[pos];
    if (ch === '"') {
      scanString();
      return;
    }
    if (ch === '{' || ch === '[') {
      const close = ch === '{' ? '}' : ']';
      pos += 1;
      let depth = 1;
      while (pos < len && depth > 0) {
        const cur = text[pos];
        if (cur === '"') scanString();
        else if (cur === '{' || cur === '[') { depth += 1; pos += 1; }
        else if (cur === '}' || cur === ']') { depth -= 1; pos += 1; }
        else pos += 1;
      }
      if (close === '}') return;
      return;
    }
    while (pos < len) {
      const code = text.charCodeAt(pos);
      if (code === 32 || code === 9 || code === 10 || code === 13 || code === 44 || code === 125 || code === 93) break;
      pos += 1;
    }
  };
  const walk = (node) => {
    skipWs();
    const ch = text[pos];
    if (ch === '{') {
      pos += 1;
      let sceneRange = null;
      while (pos < len) {
        skipWs();
        if (text[pos] === '}') { pos += 1; break; }
        const kStart = pos;
        scanString();
        const key = JSON.parse(text.slice(kStart, pos));
        skipWs();
        pos += 1;
        skipWs();
        if (key === 'scene') {
          const vStart = pos;
          skipValue();
          sceneRange = [vStart, pos];
        } else {
          walk(node && typeof node === 'object' ? node[key] : undefined);
        }
        skipWs();
        if (text[pos] === ',') pos += 1;
      }
      if (sceneRange && node && typeof node === 'object') sceneRanges.set(node, sceneRange);
      if (node && typeof node === 'object' && node.type === 'drawing' && node.attrs && typeof node.attrs === 'object') {
        const range = sceneRanges.get(node.attrs);
        if (range) node.attrs.rawScene = text.slice(range[0], range[1]);
      }
      return;
    }
    if (ch === '[') {
      pos += 1;
      let index = 0;
      while (pos < len) {
        skipWs();
        if (text[pos] === ']') { pos += 1; break; }
        walk(Array.isArray(node) ? node[index] : undefined);
        index += 1;
        skipWs();
        if (text[pos] === ',') pos += 1;
      }
      return;
    }
    skipValue();
  };
  walk(parsed);
  return parsed;
}

const attrs = (defaults) => Object.fromEntries(Object.entries(defaults).map(([name, value]) => [
  name, {
    default: value,
    rendered: false,
    parseHTML: () => undefined,
    ...(name === 'id' ? { keepOnSplit: false } : {}),
  },
]));
const id = { id: null };
const el = (tag, properties = {}, text) => {
  const node = document.createElement(tag);
  Object.assign(node, properties);
  if (text !== undefined) node.textContent = text;
  return node;
};

export function safeUrl(value, link = false) {
  if (typeof value !== 'string' || !value || utf8ByteSize(value) > 4096 || /[\s\\\x00-\x1f\x7f-\x9f]/u.test(value)) {
    return null;
  }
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
const SAFE_ID_RE = /^[A-Za-z][A-Za-z0-9_.:-]{0,254}$/u;
const safeId = (value) => (typeof value === 'string' && SAFE_ID_RE.test(value) ? value : null);
const getId = (e) => ({ id: safeId(e.getAttribute('id')) });
const safeIncludeTarget = (value) => {
  if (typeof value !== 'string' || utf8ByteSize(value) > 512) return null;
  const match = value.match(/^\{\{@(\d+)(?:#([A-Za-z][A-Za-z0-9_.:-]{0,254}))?\}\}$/u);
  if (!match) return null;
  const idNum = BigInt(match[1]);
  return idNum > 0n && idNum <= 18446744073709551615n ? value : null;
};
const safeWikiPart = (value) => {
  const trimmed = value.trim();
  return Boolean(trimmed) && !/[\x00-\x1f\x7f-\x9f[\]<>]/u.test(trimmed);
};
const safeWikilinkAttrs = (target, label) => {
  if (typeof target !== 'string') return false;
  const cleanLabel = typeof label === 'string' ? label : null;
  const bad = (s) => /[\x00-\x1f\x7f-\x9f|\\&]/u.test(s) || s.includes('{{@');
  if (bad(target) || (cleanLabel !== null && (bad(cleanLabel) || !safeWikiPart(cleanLabel)))) return false;
  if (utf8ByteSize(target) + (cleanLabel !== null ? utf8ByteSize(cleanLabel) + 1 : 0) > 512) return false;
  if (!safeWikiPart(target)) return false;
  const hashIdx = target.indexOf('#');
  const path = hashIdx >= 0 ? target.slice(0, hashIdx) : target;
  if (hashIdx >= 0 && !safeWikiPart(target.slice(hashIdx + 1))) return false;
  const slashIdx = path.indexOf('/');
  if (slashIdx >= 0) {
    if (!safeWikiPart(path.slice(0, slashIdx)) || !safeWikiPart(path.slice(slashIdx + 1))) return false;
  } else if (!safeWikiPart(path)) {
    return false;
  }
  return { target, label: cleanLabel };
};
const textBlock = (extra = {}) => ({ group: 'block', content: 'inline*', ...extra });
const block = (content) => ({ group: 'block', content });
const readSpan = (e) => ({
  colspan: Math.max(1, Math.min(64, Math.trunc(Number(e.getAttribute('colspan'))) || 1)),
  rowspan: Math.max(1, Math.min(64, Math.trunc(Number(e.getAttribute('rowspan'))) || 1)),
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

function parseJsonAttr(element, attr) {
  const raw = element.getAttribute(attr);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function container(name, defaults, makeControl, serialize = () => ({}), parse = () => ({})) {
  return node(name, block('block+'), `div[data-ox-${name}]`, (e) => ({ ...getId(e), ...parse(e) }), {
    addAttributes: () => attrs(defaults),
    parseHTML: () => [{ tag: `div[data-ox-${name}]`, priority: 60, getAttrs: (e) => ({ ...getId(e), ...parse(e) }) }],
    renderHTML: ({ node: n }) => ['div', {
      [`data-ox-${name}`]: '',
      ...(n.attrs.id ? { id: n.attrs.id } : {}),
      ...serialize(n.attrs),
    }, 0],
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

function inlineAtom(name, defaults, text, sanitize) {
  const attr = `data-ox-${name}`;
  return node(name, { group: 'inline', inline: true, atom: true, selectable: true }, null, undefined, {
    addAttributes: () => attrs(defaults),
    parseHTML: () => [{
      tag: `span[${attr}]`,
      priority: 60,
      getAttrs: (e) => {
        const parsed = parseJsonAttr(e, attr);
        return parsed ? sanitize(parsed) : false;
      },
    }],
    renderHTML: ({ node: n }) => ['span', { class: 'ox-edit-token', [attr]: JSON.stringify(n.attrs) }, text(n.attrs)],
    renderText: ({ node: n }) => text(n.attrs),
  });
}

function imageAttrs(e) {
  const src = safeUrl(e.getAttribute('src'));
  return src
    ? { src, alt: safeAttrString(e.getAttribute('alt')), title: safeAttrString(e.getAttribute('title')) }
    : false;
}

function image(name, inline) {
  return node(name, { group: inline ? 'inline' : 'block', inline, atom: true, draggable: true }, null, undefined, {
    addAttributes: () => attrs({ src: null, alt: null, title: null }),
    parseHTML: () => inline
      ? [{ tag: 'img[src]', getAttrs: imageAttrs }]
      : [{
        tag: 'figure[data-ox-block-image]',
        priority: 60,
        getAttrs: (e) => {
          const img = e.querySelector('img[src]');
          return img ? imageAttrs(img) : false;
        },
      }],
    renderHTML: ({ node: n }) => {
      const img = ['img', {
        src: safeUrl(n.attrs.src), alt: n.attrs.alt, title: n.attrs.title, loading: 'lazy',
      }];
      return inline ? img : ['figure', { 'data-ox-block-image': '' }, img];
    },
  });
}

function readCodeLanguage(e) {
  return e.firstElementChild?.className.match(/^language-([A-Za-z0-9_+.#-]{1,64})$/u)?.[1] ?? null;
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
      parseHTML: () => [
        { tag: 'span[data-ox-hard-break]', priority: 60 },
        { tag: 'br' },
      ],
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
      (e) => ({ ...getId(e), language: readCodeLanguage(e) }), {
        addAttributes: () => attrs({ ...id, language: null }),
        parseHTML: () => [{ tag: 'pre', preserveWhitespace: 'full', getAttrs: (e) => ({
          ...getId(e), language: readCodeLanguage(e),
        }) }],
        renderHTML: ({ node: n }) => ['pre', { id: n.attrs.id }, ['code', { class: n.attrs.language ? `language-${n.attrs.language}` : null }, 0]],
      }),
    node('bulletList', block('listItem+'), 'ul', getId, {
      addAttributes: () => attrs(id),
      addInputRules() { return [wrappingInputRule({ find: /^[-+*] $/, type: this.type })]; },
    }),
    node('orderedList', block('listItem+'), 'ol', (e) => ({
      ...getId(e), start: Math.min(2147483647, Math.max(1, Math.trunc(Number(e.start)) || 1)),
    }), {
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
    inlineAtom(
      'includeTag',
      { target: null },
      ({ target }) => target || 'Include',
      (p) => {
        const target = safeIncludeTarget(p.target);
        return target ? { target } : false;
      },
    ),
    inlineAtom(
      'wikilink',
      { target: null, label: null },
      ({ target, label }) => label || `[[${target}]]`,
      (p) => safeWikilinkAttrs(p.target, p.label),
    ),
    inlineAtom(
      'mention',
      { userId: null, label: null },
      ({ label }) => `@${label}`,
      (p) => {
        const label = safeAttrString(p.label);
        return Number.isInteger(p.userId) && p.userId >= 0 && p.userId <= 0xffffffff && label !== null
          ? { userId: p.userId, label }
          : false;
      },
    ),
    container(
      'callout',
      { ...id, kind: 'info' },
      (header, apply) => {
        const select = control('select', { className: 'select' }, 'Callout kind');
        select.append(...['info', 'success', 'warning', 'danger'].map((kind) => el('option', { value: kind }, kind)));
        select.addEventListener('change', () => apply({ kind: select.value }));
        header.append(select);
        return (a) => { select.value = a.kind; };
      },
      (a) => ({ 'data-kind': a.kind }),
      (e) => ({
        kind: ['info', 'success', 'warning', 'danger'].includes(e.dataset.kind) ? e.dataset.kind : 'info',
      }),
    ),
    container(
      'details',
      { ...id, summary: '', open: false },
      (header, apply) => {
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
      },
      (a) => ({ 'data-summary': a.summary ?? '', 'data-open': String(Boolean(a.open)) }),
      (e) => ({ summary: safeAttrString(e.dataset.summary) ?? '', open: e.dataset.open === 'true' }),
    ),
    node('drawing', { group: 'block', atom: true }, null, undefined, {
      addAttributes: () => attrs({ ...id, kind: 'excalidraw', src: null, alt: null, scene: null, rawScene: null }),
      parseHTML: () => [{
        tag: 'div[data-ox-drawing]',
        priority: 60,
        getAttrs: (e) => {
          const p = parseJsonAttr(e, 'data-ox-drawing');
          if (!p) return false;
          let scene = (p.scene !== null && typeof p.scene === 'object') || typeof p.scene === 'string'
            ? p.scene
            : null;
          let rawScene = null;
          if (typeof p.rawScene === 'string') {
            try {
              const checked = JSON.parse(p.rawScene);
              if ((checked !== null && typeof checked === 'object') || typeof checked === 'string') {
                scene = checked;
                rawScene = p.rawScene;
              }
            } catch {
              rawScene = null;
            }
          }
          return {
            id: safeId(typeof p.id === 'string' && p.id ? p.id : e.getAttribute('id')),
            kind: p.kind === 'drawio' ? 'drawio' : 'excalidraw',
            src: safeUrl(p.src),
            alt: safeAttrString(p.alt),
            scene,
            rawScene,
          };
        },
      }],
      renderHTML: ({ node: n }) => ['div', {
        class: 'ox-edit-drawing',
        'data-ox-drawing': JSON.stringify(n.attrs),
        ...(n.attrs.id ? { id: n.attrs.id } : {}),
      }, n.attrs.alt || 'Drawing'],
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
      parseHTML: () => [{
        tag: 'pre[data-ox-mermaid]',
        priority: 60,
        preserveWhitespace: 'full',
        getAttrs: (e) => {
          const code = safeAttrString(e.textContent ?? '', MAX_MERMAID_BYTES);
          return code !== null ? { code } : false;
        },
      }],
      renderHTML: ({ node: n }) => ['pre', { class: 'ox-mermaid', 'data-ox-mermaid': '' }, ['code', {}, n.attrs.code]],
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
        href: safeUrl(e.getAttribute('href'), true), title: safeAttrString(e.getAttribute('title')),
        target: ['_blank', '_self'].includes(e.target) ? e.target : null,
      }) }].map((rule) => ({ ...rule, getAttrs: (e) => safeUrl(e.getAttribute('href'), true) ? rule.getAttrs(e) : false })),
      renderHTML: ({ mark: m }) => ['a', { ...m.attrs, href: safeUrl(m.attrs.href, true), rel: 'noopener noreferrer' }, 0],
    }),
    Extension.create({
      name: 'oxHistory',
      addProseMirrorPlugins() {
        const { schema } = this.editor;
        const clipboardSerializer = new DOMSerializer(
          {
            ...DOMSerializer.nodesFromSchema(schema),
            hardBreak: () => ['span', { 'data-ox-hard-break': '' }, ['br']],
          },
          DOMSerializer.marksFromSchema(schema),
        );
        return [
          history(),
          new Plugin({
            props: { clipboardSerializer },
            appendTransaction(transactions, oldState, newState) {
              if (!transactions.some((tr) => tr.docChanged)) return null;
              const firstById = new Map();
              let duplicates = null;
              newState.doc.descendants((child, pos) => {
                const nodeId = child.attrs?.id;
                if (typeof nodeId !== 'string' || !nodeId) return;
                const first = firstById.get(nodeId);
                if (first === undefined) {
                  firstById.set(nodeId, { pos, node: child });
                } else {
                  if (!duplicates) duplicates = new Map();
                  let list = duplicates.get(nodeId);
                  if (!list) {
                    list = [first];
                    duplicates.set(nodeId, list);
                  }
                  list.push({ pos, node: child });
                }
              });
              if (!duplicates) return null;
              const survivingPosById = new Map();
              oldState.doc.descendants((oldNode, oldPos) => {
                const oldId = oldNode.attrs?.id;
                if (typeof oldId !== 'string' || !oldId || survivingPosById.has(oldId)) return;
                const entries = duplicates.get(oldId);
                if (!entries) return;
                let mappedPos = oldPos;
                for (const tr of transactions) {
                  const res = tr.mapping.mapResult(mappedPos, 1);
                  if (res.deleted) return;
                  mappedPos = res.pos;
                }
                const match = entries.find((entry) => entry.pos === mappedPos && entry.node.type === oldNode.type);
                if (match) survivingPosById.set(oldId, mappedPos);
              });
              const nextTr = newState.tr;
              for (const [nodeId, entries] of duplicates) {
                const keepPos = survivingPosById.get(nodeId) ?? entries[0].pos;
                for (const { pos, node: child } of entries) {
                  if (pos !== keepPos) {
                    nextTr.setNodeMarkup(pos, undefined, { ...child.attrs, id: null });
                  }
                }
              }
              return nextTr.steps.length ? nextTr : null;
            },
          }),
        ];
      },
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
    && !['colwidth', 'rawScene'].includes(key)
    && !(value === '' && ['id', 'language'].includes(key))
    && !(wireType === 'orderedList' && key === 'start' && value === 1)
    && !((wireType === 'tableCell' || wireType === 'tableHeader') && (key === 'colspan' || key === 'rowspan') && value === 1)
  ));
  if (wireType === 'drawing' && typeof attributes?.rawScene === 'string') {
    filtered.scene = new RawJson(attributes.rawScene);
  }
  const allowMarks = wireType === 'text' && parentType !== 'codeBlock';
  const wireContent = content?.length
    ? content.flatMap((child) => {
      const mapped = toWire(child, wireType);
      if (mapped.type === 'text' && typeof mapped.text === 'string' && mapped.text.length * 3 > MAX_TEXT_NODE_BYTES) {
        return splitUtf8Text(mapped.text).map((piece) => ({ ...mapped, text: piece }));
      }
      return [mapped];
    })
    : undefined;
  return {
    type: wireType,
    ...(Object.keys(filtered).length && { attrs: filtered }),
    ...(wireContent?.length && { content: wireContent }),
    ...(allowMarks && marks?.length && { marks: marks.map((m) => toWire(m, wireType)) }),
    ...(text !== undefined && { text }),
  };
}
