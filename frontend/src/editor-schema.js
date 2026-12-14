import { Extension, Mark, Node, mergeAttributes, wrappingInputRule, textblockTypeInputRule } from '@tiptap/core';
import { undo, redo, history } from '@tiptap/pm/history';
import { DOMSerializer, Fragment, Slice } from '@tiptap/pm/model';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { ReplaceStep, StepMap, dropPoint } from '@tiptap/pm/transform';

const MAX_TEXT_NODE_BYTES = 128 * 1024;
const MAX_MERMAID_BYTES = 64 * 1024;
const MAX_SCENE_BYTES = 512 * 1024;
const MAX_JSON_DEPTH = 32;
const MAX_TABLE_ROWS = 500;
const MAX_TABLE_COLS = 64;
const MAX_TABLE_CELLS = 5000;
// Match validate.rs (10,000 ProseMirror nodes / 5,000 cells) and the wiki HTML
// purifier ceilings (8,192 DOM nodes and 8,192 `<` markup tags) with headroom.
const MAX_DOC_NODES = 8000;
const MAX_HTML_TAGS = 8000;
const utf8Encoder = new TextEncoder();
const utf8ByteSize = (text) => utf8Encoder.encode(text).length;
const hasLoneSurrogate = (text) => {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = text.charCodeAt(i + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return true;
      i += 1;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
};
const sanitizeTextString = (text) => {
  let out = '';
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code === 0) continue;
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += text.slice(i, i + 2);
        i += 1;
      } else {
        out += '\ufffd';
      }
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      out += '\ufffd';
    } else {
      out += text[i];
    }
  }
  return out;
};
const safeAttrString = (value, limit = 4096) => (
  typeof value === 'string'
  && !value.includes('\0')
  && !hasLoneSurrogate(value)
  && utf8ByteSize(value) <= limit
    ? value
    : null
);
const jsonDepthAndWellFormed = (value, remaining) => {
  if (remaining <= 0) return false;
  if (value === null || typeof value === 'boolean') return true;
  if (typeof value === 'number') return Number.isFinite(value);
  if (typeof value === 'string') return !hasLoneSurrogate(value);
  if (Array.isArray(value)) return value.every((item) => jsonDepthAndWellFormed(item, remaining - 1));
  if (typeof value === 'object') {
    for (const [key, entry] of Object.entries(value)) {
      if (hasLoneSurrogate(key) || !jsonDepthAndWellFormed(entry, remaining - 1)) return false;
    }
    return true;
  }
  return false;
};
function rawJsonWellFormed(raw) {
  let i = 0;
  const len = raw.length;
  let depth = 0;
  const hex4 = (idx) => {
    if (idx + 4 > len) return -1;
    let val = 0;
    for (let k = 0; k < 4; k += 1) {
      const c = raw.charCodeAt(idx + k);
      let d;
      if (c >= 48 && c <= 57) d = c - 48;
      else if (c >= 65 && c <= 70) d = c - 55;
      else if (c >= 97 && c <= 102) d = c - 87;
      else return -1;
      val = (val << 4) | d;
    }
    return val;
  };
  const scanString = () => {
    i += 1;
    while (i < len) {
      const c = raw.charCodeAt(i);
      if (c === 34) { i += 1; return true; }
      if (c < 0x20) return false;
      if (c === 92) {
        i += 1;
        if (i >= len) return false;
        const esc = raw.charCodeAt(i);
        if (esc === 117) {
          const code = hex4(i + 1);
          if (code < 0) return false;
          i += 5;
          if (code >= 0xd800 && code <= 0xdbff) {
            if (i + 6 > len || raw.charCodeAt(i) !== 92 || raw.charCodeAt(i + 1) !== 117) return false;
            const low = hex4(i + 2);
            if (low < 0xdc00 || low > 0xdfff) return false;
            i += 6;
          } else if (code >= 0xdc00 && code <= 0xdfff) {
            return false;
          }
        } else {
          i += 1;
        }
      } else if (c >= 0xd800 && c <= 0xdbff) {
        const next = raw.charCodeAt(i + 1);
        if (!(next >= 0xdc00 && next <= 0xdfff)) return false;
        i += 2;
      } else if (c >= 0xdc00 && c <= 0xdfff) {
        return false;
      } else {
        i += 1;
      }
    }
    return false;
  };
  while (i < len) {
    const c = raw.charCodeAt(i);
    if (c === 32 || c === 9 || c === 10 || c === 13 || c === 44 || c === 58) {
      i += 1;
      continue;
    }
    if (c === 123 || c === 91) {
      if (depth >= MAX_JSON_DEPTH) return false;
      depth += 1;
      i += 1;
      continue;
    }
    if (c === 125 || c === 93) {
      if (depth === 0) return false;
      depth -= 1;
      i += 1;
      continue;
    }
    if (c === 34) {
      if (!scanString()) return false;
      let j = i;
      while (j < len) {
        const ws = raw.charCodeAt(j);
        if (ws === 32 || ws === 9 || ws === 10 || ws === 13) j += 1;
        else break;
      }
      if (raw.charCodeAt(j) !== 58 && depth >= MAX_JSON_DEPTH) return false;
      continue;
    }
    if (depth >= MAX_JSON_DEPTH) return false;
    const start = i;
    while (i < len) {
      const tc = raw.charCodeAt(i);
      if (tc === 32 || tc === 9 || tc === 10 || tc === 13 || tc === 44 || tc === 58 || tc === 125 || tc === 93) break;
      i += 1;
    }
    const token = raw.slice(start, i);
    if (token !== 'true' && token !== 'false' && token !== 'null' && !Number.isFinite(Number(token))) {
      return false;
    }
  }
  return depth === 0;
}

function safeDrawingScene(sceneCandidate, rawSceneCandidate) {
  if (typeof rawSceneCandidate === 'string'
    && utf8ByteSize(rawSceneCandidate) <= MAX_SCENE_BYTES
    && rawJsonWellFormed(rawSceneCandidate)) {
    try {
      const checked = JSON.parse(rawSceneCandidate);
      if (((checked !== null && typeof checked === 'object') || typeof checked === 'string')
        && jsonDepthAndWellFormed(checked, MAX_JSON_DEPTH)
        && utf8ByteSize(JSON.stringify(checked)) <= MAX_SCENE_BYTES) {
        return { scene: checked, rawScene: rawSceneCandidate };
      }
    } catch {
      // Fall through to sceneCandidate validation.
    }
  }
  if (((sceneCandidate !== null && typeof sceneCandidate === 'object') || typeof sceneCandidate === 'string')
    && jsonDepthAndWellFormed(sceneCandidate, MAX_JSON_DEPTH)) {
    const serialized = JSON.stringify(sceneCandidate);
    if (typeof serialized === 'string'
      && !hasLoneSurrogate(serialized)
      && utf8ByteSize(serialized) <= MAX_SCENE_BYTES) {
      return { scene: sceneCandidate, rawScene: null };
    }
  }
  return { scene: null, rawScene: null };
}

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
  if (typeof value !== 'string' || !value || hasLoneSurrogate(value) || utf8ByteSize(value) > 4096
    || /[\s\\\x00-\x1f\x7f-\x9f]/u.test(value)) {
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
const SAFE_LANGUAGE_RE = /^[A-Za-z0-9_+.#-]{1,64}$/u;
const safeId = (value) => (typeof value === 'string' && SAFE_ID_RE.test(value) ? value : null);
const safeLanguage = (value) => (typeof value === 'string' && SAFE_LANGUAGE_RE.test(value) ? value : null);
const safeStart = (value) => (Number.isInteger(value) && value >= 1 && value <= 2147483647 ? value : 1);
const safeSpan = (value) => (Number.isInteger(value) && value >= 1 && value <= MAX_TABLE_COLS ? value : 1);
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
  return Boolean(trimmed) && !hasLoneSurrogate(trimmed) && !/[\x00-\x1f\x7f-\x9f[\]<>]/u.test(trimmed);
};
const safeWikilinkAttrs = (target, label) => {
  if (typeof target !== 'string' || hasLoneSurrogate(target)) return false;
  const cleanLabel = typeof label === 'string' ? label : null;
  if (cleanLabel !== null && hasLoneSurrogate(cleanLabel)) return false;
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

function extractJsonObjectMemberRaw(raw, targetKey) {
  if (typeof raw !== 'string') return null;
  let i = 0;
  const len = raw.length;
  const skipWs = () => {
    while (i < len) {
      const c = raw.charCodeAt(i);
      if (c === 32 || c === 9 || c === 10 || c === 13) i += 1;
      else break;
    }
  };
  const scanString = () => {
    if (raw.charCodeAt(i) !== 34) return null;
    const start = i;
    i += 1;
    while (i < len) {
      const c = raw.charCodeAt(i);
      if (c === 92) {
        i += 2;
      } else if (c === 34) {
        i += 1;
        return raw.slice(start, i);
      } else {
        i += 1;
      }
    }
    return null;
  };
  const scanValue = (depth) => {
    skipWs();
    if (i >= len || depth > MAX_JSON_DEPTH) return null;
    const start = i;
    const c = raw.charCodeAt(i);
    if (c === 34) {
      return scanString();
    }
    if (c === 123 || c === 91) {
      let open = 1;
      let d = depth + 1;
      i += 1;
      while (i < len && open > 0) {
        const ch = raw.charCodeAt(i);
        if (ch === 34) {
          if (!scanString()) return null;
          continue;
        }
        if (ch === 123 || ch === 91) {
          open += 1;
          d += 1;
          if (d > MAX_JSON_DEPTH) return null;
        } else if (ch === 125 || ch === 93) {
          open -= 1;
          d -= 1;
        }
        i += 1;
      }
      return open === 0 ? raw.slice(start, i) : null;
    }
    while (i < len) {
      const tc = raw.charCodeAt(i);
      if (tc === 32 || tc === 9 || tc === 10 || tc === 13 || tc === 44 || tc === 125 || tc === 93) break;
      i += 1;
    }
    return i > start ? raw.slice(start, i) : null;
  };

  skipWs();
  if (raw.charCodeAt(i) !== 123) return null;
  i += 1;
  let found = null;
  while (i < len) {
    skipWs();
    if (raw.charCodeAt(i) === 125) return found;
    const keyToken = scanString();
    if (!keyToken) return null;
    let decodedKey;
    try {
      decodedKey = JSON.parse(keyToken);
    } catch {
      return null;
    }
    skipWs();
    if (raw.charCodeAt(i) !== 58) return null;
    i += 1;
    const valToken = scanValue(0);
    if (valToken === null) return null;
    if (decodedKey === targetKey) found = valToken;
    skipWs();
    if (raw.charCodeAt(i) === 44) {
      i += 1;
      continue;
    }
    if (raw.charCodeAt(i) === 125) return found;
    return null;
  }
  return null;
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

function textGuardCount(text, splitBrackets = true, checkTrailing = false) {
  if (!text) return 0;
  let guards = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text.charCodeAt(i);
    if (ch === 123 && text.charCodeAt(i + 1) === 123 && text.charCodeAt(i + 2) === 64) {
      guards += 1;
    } else if (splitBrackets && ch === 91 && text.charCodeAt(i + 1) === 91) {
      guards += 1;
    }
  }
  if (checkTrailing) {
    const last = text.charCodeAt(text.length - 1);
    if (last === 123 || (splitBrackets && (last === 91 || last === 92))) guards += 1;
  }
  return guards;
}

function renderedCost(pmNode, inCode = false) {
  switch (pmNode.type.name) {
    case 'text': {
      const hasCode = inCode || pmNode.marks.some((m) => m.type.name === 'code');
      const guards = textGuardCount(pmNode.text, !hasCode, true);
      return {
        nodes: 1 + pmNode.marks.length + guards * 3,
        tags: 2 * pmNode.marks.length + guards * 2,
      };
    }
    case 'hardBreak':
    case 'horizontalRule':
    case 'image':
      return { nodes: 1, tags: 1 };
    case 'blockImage':
      return { nodes: 2, tags: 3 };
    case 'drawing': {
      if (pmNode.attrs?.src) return { nodes: 2, tags: 3 };
      const guards = textGuardCount(pmNode.attrs?.alt ?? '', true, false);
      return { nodes: 2 + guards * 3, tags: 2 + guards * 2 };
    }
    case 'mention': {
      const guards = textGuardCount(pmNode.attrs?.label ?? '', true, false);
      return { nodes: 2 + guards * 3, tags: 2 + guards * 2 };
    }
    case 'taskItem':
    case 'codeBlock':
      return { nodes: 2, tags: 4 };
    case 'details': {
      const guards = textGuardCount(pmNode.attrs?.summary ?? '', true, false);
      return { nodes: 3 + guards * 3, tags: 4 + guards * 2 };
    }
    case 'mermaid': {
      const guards = textGuardCount(pmNode.attrs?.code ?? '', false, false);
      return { nodes: 3 + guards * 3, tags: 4 + guards * 2 };
    }
    case 'table':
      return { nodes: 2, tags: 4 };
    default:
      return { nodes: 1, tags: 2 };
  }
}

function countNonTableCost(pmNode, inCode = false, isRoot = false) {
  if (pmNode.type.name === 'table') return { nodes: 0, tags: 0 };
  const self = isRoot ? { nodes: 1, tags: 0 } : renderedCost(pmNode, inCode);
  if (pmNode.childCount === 0) return self;
  const childInCode = inCode || pmNode.type.name === 'codeBlock';
  let innerNodes = 0;
  let innerTags = 0;
  for (let i = 0; i < pmNode.childCount; i += 1) {
    const child = countNonTableCost(pmNode.child(i), childInCode, false);
    innerNodes += child.nodes;
    innerTags += child.tags;
  }
  if (!isRoot && innerNodes === 0) {
    // Reserve space for a fallback empty paragraph if all inner tables are dropped.
    innerNodes = 1;
    innerTags = 2;
  }
  return { nodes: self.nodes + innerNodes, tags: self.tags + innerTags };
}

function isTableStructureName(name) {
  return name === 'table' || name === 'tableRow' || name === 'tableCell' || name === 'tableHeader';
}

function countNonTableSliceCost(fragment, inCode = false) {
  let nodes = 0;
  let tags = 0;
  for (let i = 0; i < fragment.childCount; i += 1) {
    const child = fragment.child(i);
    if (isTableStructureName(child.type.name)) continue;
    const cost = countNonTableCost(child, inCode, false);
    nodes += cost.nodes;
    tags += cost.tags;
  }
  return { nodes, tags };
}

function fragmentHasTableContent(fragment) {
  for (let i = 0; i < fragment.childCount; i += 1) {
    const child = fragment.child(i);
    if (isTableStructureName(child.type.name) || (child.childCount > 0 && fragmentHasTableContent(child.content))) {
      return true;
    }
  }
  return false;
}

function docBudgetCost(pmNode, inCode = false, isRoot = true) {
  const self = isRoot ? { nodes: 1, tags: 0 } : renderedCost(pmNode, inCode);
  const selfCells = pmNode.type.name === 'tableCell' || pmNode.type.name === 'tableHeader' ? 1 : 0;
  if (pmNode.childCount === 0) {
    return { cells: selfCells, nodes: self.nodes, tags: self.tags };
  }
  const childInCode = inCode || pmNode.type.name === 'codeBlock';
  let cells = selfCells;
  let nodes = self.nodes;
  let tags = self.tags;
  for (let i = 0; i < pmNode.childCount; i += 1) {
    const child = docBudgetCost(pmNode.child(i), childInCode, false);
    cells += child.cells;
    nodes += child.nodes;
    tags += child.tags;
  }
  return { cells, nodes, tags };
}

function fragmentBudgetCost(fragment, inCode = false) {
  let cells = 0;
  let nodes = 0;
  let tags = 0;
  for (let i = 0; i < fragment.childCount; i += 1) {
    const child = docBudgetCost(fragment.child(i), inCode, false);
    cells += child.cells;
    nodes += child.nodes;
    tags += child.tags;
  }
  return { cells, nodes, tags };
}

function survivingNodeCost(pmNode, pos, selFrom, selTo, inCode = false, isRoot = false) {
  if (!isRoot && selFrom < selTo && pos >= selFrom && pos + pmNode.nodeSize <= selTo) {
    return { cells: 0, nodes: 0, tags: 0 };
  }
  const self = isRoot ? { nodes: 1, tags: 0 } : renderedCost(pmNode, inCode);
  const selfCells = pmNode.type.name === 'tableCell' || pmNode.type.name === 'tableHeader' ? 1 : 0;
  if (pmNode.childCount === 0) {
    return { cells: selfCells, nodes: self.nodes, tags: self.tags };
  }
  const childInCode = inCode || pmNode.type.name === 'codeBlock';
  let cells = selfCells;
  let nodes = self.nodes;
  let tags = self.tags;
  let offset = isRoot ? 0 : pos + 1;
  for (let i = 0; i < pmNode.childCount; i += 1) {
    const child = pmNode.child(i);
    const childCost = survivingNodeCost(child, offset, selFrom, selTo, childInCode, false);
    cells += childCost.cells;
    nodes += childCost.nodes;
    tags += childCost.tags;
    offset += child.nodeSize;
  }
  return { cells, nodes, tags };
}

function tableCapacityOverflow(doc) {
  let overflow = 0;
  doc.descendants((pmNode) => {
    if (pmNode.type.name !== 'table') return;
    const rowCount = pmNode.childCount;
    if (rowCount > MAX_TABLE_ROWS) overflow += rowCount - MAX_TABLE_ROWS;
    const occupied = new Int32Array(MAX_TABLE_COLS);
    for (let r = 0; r < rowCount; r += 1) {
      const row = pmNode.child(r);
      let col = 0;
      for (let i = 0; i < row.childCount; i += 1) {
        while (col < MAX_TABLE_COLS && occupied[col] > r) col += 1;
        const cell = row.child(i);
        const width = safeSpan(cell.attrs.colspan);
        const height = safeSpan(cell.attrs.rowspan);
        if (col + width > MAX_TABLE_COLS) {
          overflow += col + width - MAX_TABLE_COLS;
        } else {
          for (let c = col; c < col + width; c += 1) {
            if (occupied[c] > r) overflow += 1;
          }
          occupied.fill(Math.min(rowCount, r + height), col, col + width);
        }
        col += width;
      }
    }
  });
  return overflow;
}

function invalidTableCount(doc) {
  let invalid = 0;
  doc.descendants((pmNode) => {
    if (pmNode.type.name === 'table' && !fitsTable(pmNode, Infinity)) invalid += 1;
  });
  return invalid;
}

function coalesceRanges(ranges) {
  if (ranges.length <= 3) return ranges;
  const out = [ranges[0], ranges[1], ranges[2]];
  for (let i = 3; i < ranges.length; i += 3) {
    const start = ranges[i];
    const oldSize = ranges[i + 1];
    const newSize = ranges[i + 2];
    const lastIdx = out.length - 3;
    if (out[lastIdx] + out[lastIdx + 1] === start) {
      out[lastIdx + 1] += oldSize;
      out[lastIdx + 2] += newSize;
    } else {
      out.push(start, oldSize, newSize);
    }
  }
  return out;
}

function tableOwnStats(table) {
  let cells = 0;
  let nodes = 2;
  let tags = 4;
  for (let r = 0; r < table.childCount; r += 1) {
    const row = table.child(r);
    nodes += 1;
    tags += 2;
    for (let i = 0; i < row.childCount; i += 1) {
      cells += 1;
      const cell = countNonTableCost(row.child(i), false);
      nodes += cell.nodes;
      tags += cell.tags;
    }
  }
  return { cells, nodes, tags };
}

function fitsTable(table, maxCells = MAX_TABLE_CELLS) {
  const rowCount = table.childCount;
  if (rowCount === 0 || rowCount > MAX_TABLE_ROWS) return false;
  const occupied = new Int32Array(MAX_TABLE_COLS);
  let cells = 0;
  for (let r = 0; r < rowCount; r += 1) {
    const row = table.child(r);
    if (row.childCount === 0) return false;
    let col = 0;
    for (let i = 0; i < row.childCount; i += 1) {
      cells += 1;
      if (cells > maxCells) return false;
      const cell = row.child(i);
      while (col < MAX_TABLE_COLS && occupied[col] > r) col += 1;
      const width = cell.attrs.colspan ?? 1;
      const height = cell.attrs.rowspan ?? 1;
      if (!Number.isInteger(width) || width < 1 || width > MAX_TABLE_COLS
        || !Number.isInteger(height) || height < 1 || height > MAX_TABLE_COLS) {
        return false;
      }
      if (col + width > MAX_TABLE_COLS || r + height > rowCount) return false;
      for (let c = col; c < col + width; c += 1) {
        if (occupied[c] > r) return false;
      }
      occupied.fill(r + height, col, col + width);
      col += width;
    }
  }
  return true;
}

function fitsPlan(plannedRows) {
  const rowCount = plannedRows.length;
  if (rowCount === 0 || rowCount > MAX_TABLE_ROWS) return false;
  const occupied = new Int32Array(MAX_TABLE_COLS);
  for (let r = 0; r < rowCount; r += 1) {
    const row = plannedRows[r];
    if (!row.cells.length) return false;
    let col = 0;
    for (const entry of row.cells) {
      while (col < MAX_TABLE_COLS && occupied[col] > r) col += 1;
      if (col + entry.colspan > MAX_TABLE_COLS || r + entry.rowspan > rowCount) return false;
      for (let c = col; c < col + entry.colspan; c += 1) {
        if (occupied[c] > r) return false;
      }
      occupied.fill(r + entry.rowspan, col, col + entry.colspan);
      col += entry.colspan;
    }
  }
  return true;
}

function planTableLayout(table, maxCells, maxNodes, maxTags) {
  if (maxCells <= 0 || maxNodes < 5 || maxTags < 10) return null;
  const stats = tableOwnStats(table);
  if (stats.nodes <= maxNodes && stats.tags <= maxTags && fitsTable(table, maxCells)) {
    return { unchanged: true, totalCells: stats.cells, totalNodes: stats.nodes, totalTags: stats.tags };
  }
  const rowCount = Math.min(table.childCount, MAX_TABLE_ROWS);
  const occupied = new Int32Array(MAX_TABLE_COLS);
  const planned = [];
  let totalCells = 0;
  let totalNodes = 2;
  let totalTags = 4;
  let fallback = false;
  let budgetExhausted = false;
  for (let r = 0; r < rowCount && totalCells < maxCells && !budgetExhausted; r += 1) {
    const row = table.child(r);
    const targetCols = Math.min(row.childCount, MAX_TABLE_COLS);
    const cells = [];
    let col = 0;
    for (let i = 0; i < targetCols && totalCells < maxCells; i += 1) {
      while (col < MAX_TABLE_COLS && occupied[col] > r) col += 1;
      if (col >= MAX_TABLE_COLS) {
        fallback = true;
        break;
      }
      const cell = row.child(i);
      const cellCost = countNonTableCost(cell, false);
      const addNodes = (cells.length === 0 ? 1 : 0) + cellCost.nodes;
      const addTags = (cells.length === 0 ? 2 : 0) + cellCost.tags;
      if (totalNodes + addNodes > maxNodes || totalTags + addTags > maxTags) {
        budgetExhausted = true;
        break;
      }
      let freeCols = 0;
      while (col + freeCols < MAX_TABLE_COLS && occupied[col + freeCols] <= r) freeCols += 1;
      const rawW = safeSpan(cell.attrs.colspan);
      const rawH = safeSpan(cell.attrs.rowspan);
      const remainingInRow = targetCols - 1 - i;
      const roomForRest = Math.max(1, MAX_TABLE_COLS - col - remainingInRow);
      const width = Math.max(1, Math.min(rawW, freeCols, roomForRest, MAX_TABLE_COLS));
      const height = Math.max(1, Math.min(rawH, rowCount - r, MAX_TABLE_COLS));
      occupied.fill(r + height, col, col + width);
      col += width;
      cells.push({ index: i, colspan: width, rowspan: height });
      totalCells += 1;
      totalNodes += addNodes;
      totalTags += addTags;
    }
    if (fallback) break;
    if (cells.length === 0) {
      if (budgetExhausted) break;
      fallback = true;
      break;
    }
    planned.push({ index: r, cells });
  }
  if (!fallback && fitsPlan(planned)) {
    return { unchanged: false, rows: planned, totalCells, totalNodes, totalTags };
  }
  const flatRows = [];
  let flatCells = 0;
  let flatNodes = 2;
  let flatTags = 4;
  for (let r = 0; r < rowCount && flatCells < maxCells; r += 1) {
    const row = table.child(r);
    const maxCols = Math.min(row.childCount, MAX_TABLE_COLS, maxCells - flatCells);
    if (maxCols <= 0) break;
    const cells = [];
    for (let i = 0; i < maxCols; i += 1) {
      const cellCost = countNonTableCost(row.child(i), false);
      const addNodes = (cells.length === 0 ? 1 : 0) + cellCost.nodes;
      const addTags = (cells.length === 0 ? 2 : 0) + cellCost.tags;
      if (flatNodes + addNodes > maxNodes || flatTags + addTags > maxTags) break;
      cells.push({ index: i, colspan: 1, rowspan: 1 });
      flatCells += 1;
      flatNodes += addNodes;
      flatTags += addTags;
    }
    if (cells.length === 0) break;
    flatRows.push({ index: r, cells });
  }
  return flatRows.length
    ? { unchanged: false, rows: flatRows, totalCells: flatCells, totalNodes: flatNodes, totalTags: flatTags }
    : null;
}

const avlH = (n) => (n ? n.h : 0);
const avlApply = (n, d) => { if (n && d) { n.pos += d; n.lazy += d; } };
const avlPush = (n) => {
  if (n && n.lazy) {
    avlApply(n.left, n.lazy);
    avlApply(n.right, n.lazy);
    n.lazy = 0;
  }
};
const avlUpd = (n) => {
  n.h = 1 + Math.max(avlH(n.left), avlH(n.right));
  return n;
};
const avlRotR = (y) => {
  avlPush(y);
  const x = y.left;
  avlPush(x);
  y.left = x.right;
  x.right = avlUpd(y);
  return avlUpd(x);
};
const avlRotL = (x) => {
  avlPush(x);
  const y = x.right;
  avlPush(y);
  x.right = y.left;
  y.left = avlUpd(x);
  return avlUpd(y);
};
const avlBal = (n) => {
  const bf = avlH(n.left) - avlH(n.right);
  if (bf > 1) {
    avlPush(n.left);
    if (avlH(n.left.left) < avlH(n.left.right)) n.left = avlRotL(n.left);
    return avlRotR(n);
  }
  if (bf < -1) {
    avlPush(n.right);
    if (avlH(n.right.right) < avlH(n.right.left)) n.right = avlRotR(n.right);
    return avlRotL(n);
  }
  return avlUpd(n);
};
const avlJoinRight = (l, k, r) => {
  if (avlH(l) <= avlH(r) + 1) {
    k.left = l;
    k.right = r;
    k.lazy = 0;
    return avlUpd(k);
  }
  avlPush(l);
  l.right = avlJoinRight(l.right, k, r);
  return avlBal(l);
};
const avlJoinLeft = (l, k, r) => {
  if (avlH(r) <= avlH(l) + 1) {
    k.left = l;
    k.right = r;
    k.lazy = 0;
    return avlUpd(k);
  }
  avlPush(r);
  r.left = avlJoinLeft(l, k, r.left);
  return avlBal(r);
};
const avlJoin = (l, k, r) => {
  if (avlH(l) > avlH(r) + 1) return avlJoinRight(l, k, r);
  if (avlH(r) > avlH(l) + 1) return avlJoinLeft(l, k, r);
  k.left = l;
  k.right = r;
  k.lazy = 0;
  return avlUpd(k);
};
const avlPopMax = (n) => {
  avlPush(n);
  if (!n.right) return [n.left, n];
  const [rest, max] = avlPopMax(n.right);
  n.right = rest;
  return [avlBal(n), max];
};
const avlJoin2 = (l, r) => {
  if (!l) return r;
  if (!r) return l;
  const [rest, max] = avlPopMax(l);
  max.left = null;
  max.right = null;
  return avlJoin(rest, max, r);
};
const avlSplit = (n, key) => {
  if (!n) return [null, null];
  avlPush(n);
  const { left, right } = n;
  n.left = null;
  n.right = null;
  if (n.pos < key) {
    const [lt, ge] = avlSplit(right, key);
    return [avlJoin(left, n, lt), ge];
  }
  const [lt, ge] = avlSplit(left, key);
  return [lt, avlJoin(ge, n, right)];
};
const avlBuild = (items, lo, hi) => {
  if (lo >= hi) return null;
  const mid = (lo + hi) >> 1;
  const item = items[mid];
  return avlUpd({
    pos: item.pos,
    id: item.id,
    type: item.type,
    lazy: 0,
    h: 1,
    left: avlBuild(items, lo, mid),
    right: avlBuild(items, mid + 1, hi),
  });
};
const avlMinPos = (n) => {
  let cur = n;
  while (cur) {
    avlPush(cur);
    if (!cur.left) return cur.pos;
    cur = cur.left;
  }
  return Infinity;
};
const avlMaxPos = (n) => {
  let cur = n;
  while (cur) {
    avlPush(cur);
    if (!cur.right) return cur.pos;
    cur = cur.right;
  }
  return -Infinity;
};
const avlUnion = (a, b) => {
  if (!a) return b;
  if (!b) return a;
  avlPush(a);
  const { left, right } = a;
  a.left = null;
  a.right = null;
  const [lt, ge] = avlSplit(b, a.pos);
  return avlJoin(avlUnion(left, lt), a, avlUnion(right, ge));
};
const avlMergeSubtree = (root, sub) => {
  if (!sub) return root;
  if (!root) return sub;
  const subMin = avlMinPos(sub);
  const [lt, ge] = avlSplit(root, subMin);
  if (!ge || avlMaxPos(sub) < avlMinPos(ge)) {
    return avlJoin2(avlJoin2(lt, sub), ge);
  }
  return avlJoin2(lt, avlUnion(sub, ge));
};
const avlVisit = (n, fn) => {
  if (!n) return;
  avlPush(n);
  avlVisit(n.left, fn);
  fn(n);
  avlVisit(n.right, fn);
};

function mapSurvivingCandidates(candidates, transactions, duplicates) {
  const survivingPosById = new Map();
  if (!candidates.length) return survivingPosById;
  let root = avlBuild(candidates, 0, candidates.length);
  for (const tr of transactions) {
    const { maps, from, to, mirror } = tr.mapping;
    const mirrorMap = mirror?.length ? new Map() : null;
    if (mirrorMap) {
      for (let m = 0; m < mirror.length; m += 2) {
        mirrorMap.set(mirror[m], mirror[m + 1]);
        mirrorMap.set(mirror[m + 1], mirror[m]);
      }
    }
    const pendingAfter = mirrorMap ? new Map() : null;
    const corrStartsCache = mirrorMap ? new Map() : null;
    const getCorrStarts = (corr) => {
      let starts = corrStartsCache.get(corr);
      if (!starts) {
        starts = [];
        maps[corr].forEach((_os, _oe, newStart) => { starts.push(newStart); });
        corrStartsCache.set(corr, starts);
      }
      return starts;
    };
    for (let i = from; i < to; i += 1) {
      if (root) {
        const corr = mirrorMap?.get(i);
        const canRecover = corr !== undefined && corr > i && corr < to;
        let remaining = root;
        let done = null;
        let diff = 0;
        let rangeIdx = 0;
        maps[i].forEach((oldStart, oldEnd, newStart, newEnd) => {
          const curIdx = rangeIdx;
          rangeIdx += 1;
          const oldSize = oldEnd - oldStart;
          const newSize = newEnd - newStart;
          if (remaining) {
            const [before, atOrAfter] = avlSplit(remaining, oldStart);
            if (before) {
              avlApply(before, diff);
              done = avlJoin2(done, before);
            }
            const [matched, after] = avlSplit(atOrAfter, oldEnd + 1);
            if (matched) {
              if (oldSize === 0) {
                avlApply(matched, newEnd - oldEnd);
                done = avlJoin2(done, matched);
              } else {
                const [deletedPart, atEnd] = avlSplit(matched, oldEnd);
                if (deletedPart && canRecover) {
                  const base = getCorrStarts(corr)[curIdx];
                  if (base !== undefined) {
                    avlApply(deletedPart, base - oldStart);
                    let list = pendingAfter.get(corr);
                    if (!list) {
                      list = [];
                      pendingAfter.set(corr, list);
                    }
                    list.push(deletedPart);
                  }
                }
                if (atEnd) {
                  avlApply(atEnd, newEnd - oldEnd);
                  done = avlJoin2(done, atEnd);
                }
              }
            }
            remaining = after;
          }
          diff += newSize - oldSize;
        });
        if (remaining) {
          avlApply(remaining, diff);
          done = avlJoin2(done, remaining);
        }
        root = done;
      }
      const recovered = pendingAfter?.get(i);
      if (recovered) {
        pendingAfter.delete(i);
        for (const sub of recovered) {
          root = avlMergeSubtree(root, sub);
        }
      }
      if (!root && (!pendingAfter || pendingAfter.size === 0)) break;
    }
    if (!root) break;
  }
  avlVisit(root, (item) => {
    if (!survivingPosById.has(item.id) && duplicates.get(item.id)?.get(item.pos) === item.type) {
      survivingPosById.set(item.id, item.pos);
    }
  });
  return survivingPosById;
}

function sanitizeMarks(marks) {
  if (!marks.length) return marks;
  let changed = false;
  const seen = new Set();
  const out = [];
  for (const m of marks) {
    if (seen.has(m.type)) {
      changed = true;
      continue;
    }
    if (m.type.name === 'link') {
      const href = safeUrl(m.attrs.href, true);
      if (!href) {
        changed = true;
        continue;
      }
      const title = safeAttrString(m.attrs.title);
      const target = ['_blank', '_self'].includes(m.attrs.target) ? m.attrs.target : null;
      seen.add(m.type);
      if (href === m.attrs.href && title === m.attrs.title && target === m.attrs.target) {
        out.push(m);
      } else {
        changed = true;
        out.push(m.type.create({ href, title, target }));
      }
    } else {
      seen.add(m.type);
      out.push(m);
    }
  }
  return changed ? out : marks;
}

function sanitizeNodeAttrs(pmNode) {
  const a = pmNode.attrs ?? {};
  switch (pmNode.type.name) {
    case 'paragraph':
    case 'blockquote':
    case 'bulletList':
    case 'taskList':
    case 'table':
      return { id: safeId(a.id) };
    case 'heading':
      return { id: safeId(a.id), level: Number.isInteger(a.level) && a.level >= 1 && a.level <= 6 ? a.level : 1 };
    case 'codeBlock':
      return { id: safeId(a.id), language: safeLanguage(a.language) };
    case 'orderedList':
      return { id: safeId(a.id), start: safeStart(a.start) };
    case 'taskItem':
      return { checked: Boolean(a.checked) };
    case 'tableHeader':
    case 'tableCell':
      return { colspan: safeSpan(a.colspan), rowspan: safeSpan(a.rowspan) };
    case 'callout':
      return { id: safeId(a.id), kind: ['info', 'success', 'warning', 'danger'].includes(a.kind) ? a.kind : 'info' };
    case 'details':
      return { id: safeId(a.id), summary: safeAttrString(a.summary) ?? '', open: Boolean(a.open) };
    case 'image':
    case 'blockImage': {
      const src = safeUrl(a.src);
      return src ? { src, alt: safeAttrString(a.alt), title: safeAttrString(a.title) } : null;
    }
    case 'includeTag': {
      const target = safeIncludeTarget(a.target);
      return target ? { target } : null;
    }
    case 'wikilink':
      return safeWikilinkAttrs(a.target, a.label) || null;
    case 'mention': {
      const label = safeAttrString(a.label);
      return Number.isInteger(a.userId) && a.userId >= 0 && a.userId <= 0xffffffff && label !== null
        ? { userId: a.userId, label }
        : null;
    }
    case 'drawing': {
      const { scene, rawScene } = safeDrawingScene(a.scene, a.rawScene);
      return {
        id: safeId(a.id),
        kind: a.kind === 'drawio' ? 'drawio' : 'excalidraw',
        src: safeUrl(a.src),
        alt: safeAttrString(a.alt),
        scene,
        rawScene,
      };
    }
    case 'mermaid':
      return { code: safeAttrString(a.code, MAX_MERMAID_BYTES) ?? '' };
    default:
      return a;
  }
}

function attrsEqual(left, right) {
  const keys = Object.keys(right);
  if (Object.keys(left).length !== keys.length) return false;
  for (const key of keys) {
    if (left[key] !== right[key]) return false;
  }
  return true;
}

function sanitizePastedTable(table, tableAttrs, cleanMarks, budget) {
  const plan = planTableLayout(table, budget.remainingCells, budget.remainingNodes, budget.remainingTags);
  if (!plan) return null;
  budget.remainingCells -= plan.totalCells;
  budget.remainingNodes -= plan.totalNodes;
  budget.remainingTags -= plan.totalTags;
  let changed = !attrsEqual(table.attrs, tableAttrs) || cleanMarks !== table.marks || !plan.unchanged;
  const rows = [];
  const rowPlan = plan.unchanged
    ? Array.from({ length: table.childCount }, (_, r) => ({
      index: r,
      cells: Array.from({ length: table.child(r).childCount }, (_, i) => {
        const cell = table.child(r).child(i);
        return { index: i, colspan: safeSpan(cell.attrs.colspan), rowspan: safeSpan(cell.attrs.rowspan) };
      }),
    }))
    : plan.rows;
  for (const plannedRow of rowPlan) {
    const row = table.child(plannedRow.index);
    let rowChanged = plannedRow.cells.length !== row.childCount;
    const cells = [];
    for (const plannedCell of plannedRow.cells) {
      const cell = row.child(plannedCell.index);
      const cellContent = sanitizePastedFragment(cell.content, cell.type.name, budget);
      const cellAttrs = { colspan: plannedCell.colspan, rowspan: plannedCell.rowspan };
      const cellMarks = cell.marks.length ? [] : cell.marks;
      if (cellContent !== cell.content || !attrsEqual(cell.attrs, cellAttrs) || cellMarks !== cell.marks) {
        rowChanged = true;
        if (cell.type.validContent(cellContent)) {
          cells.push(cell.type.create(cellAttrs, cellContent, cellMarks));
        } else {
          cells.push(cell.type.createAndFill(cellAttrs, null, cellMarks));
        }
      } else {
        cells.push(cell);
      }
    }
    if (rowChanged) {
      changed = true;
      rows.push(row.copy(Fragment.fromArray(cells)));
    } else {
      rows.push(row);
    }
  }
  return changed ? table.type.create(tableAttrs, Fragment.fromArray(rows), cleanMarks) : table;
}

function sanitizePastedNode(pmNode, parentName, budget) {
  if (pmNode.isText) {
    const cleanText = sanitizeTextString(pmNode.text);
    if (!cleanText) return null;
    const cleanMarks = parentName === 'codeBlock' ? [] : sanitizeMarks(pmNode.marks);
    if (cleanText === pmNode.text && cleanMarks === pmNode.marks) return pmNode;
    return pmNode.type.schema.text(cleanText, cleanMarks);
  }
  const nextAttrs = sanitizeNodeAttrs(pmNode);
  if (!nextAttrs) return null;
  const cleanMarks = pmNode.isInline && parentName !== 'codeBlock'
    ? sanitizeMarks(pmNode.marks)
    : (pmNode.marks.length ? [] : pmNode.marks);
  if (pmNode.type.name === 'table') {
    return sanitizePastedTable(pmNode, nextAttrs, cleanMarks, budget);
  }
  if (pmNode.type.name === 'tableRow') {
    const maxCols = Math.min(pmNode.childCount, MAX_TABLE_COLS);
    const cells = [];
    let rowNodes = 1;
    let rowTags = 2;
    for (let i = 0; i < maxCols && budget.remainingCells > 0; i += 1) {
      const cell = pmNode.child(i);
      const cost = countNonTableCost(cell, false);
      const needNodes = (cells.length === 0 ? rowNodes : 0) + cost.nodes;
      const needTags = (cells.length === 0 ? rowTags : 0) + cost.tags;
      if (needNodes > budget.remainingNodes || needTags > budget.remainingTags) break;
      budget.remainingCells -= 1;
      budget.remainingNodes -= needNodes;
      budget.remainingTags -= needTags;
      const cellAttrs = sanitizeNodeAttrs(cell);
      const cellContent = sanitizePastedFragment(cell.content, cell.type.name, budget);
      const cellMarks = cell.marks.length ? [] : cell.marks;
      if (cellContent !== cell.content || !attrsEqual(cell.attrs, cellAttrs) || cellMarks !== cell.marks) {
        cells.push(cell.type.validContent(cellContent)
          ? cell.type.create(cellAttrs, cellContent, cellMarks)
          : cell.type.createAndFill(cellAttrs, null, cellMarks));
      } else {
        cells.push(cell);
      }
    }
    return cells.length ? pmNode.copy(Fragment.fromArray(cells)) : null;
  }
  if (pmNode.type.name === 'tableCell' || pmNode.type.name === 'tableHeader') {
    const cost = countNonTableCost(pmNode, false);
    if (budget.remainingCells < 1 || budget.remainingNodes < cost.nodes || budget.remainingTags < cost.tags) {
      return null;
    }
    budget.remainingCells -= 1;
    budget.remainingNodes -= cost.nodes;
    budget.remainingTags -= cost.tags;
  }
  const nextContent = pmNode.isLeaf ? pmNode.content : sanitizePastedFragment(pmNode.content, pmNode.type.name, budget);
  if (!attrsEqual(pmNode.attrs, nextAttrs) || nextContent !== pmNode.content || cleanMarks !== pmNode.marks) {
    if (pmNode.isLeaf || pmNode.type.validContent(nextContent)) {
      return pmNode.type.create(nextAttrs, nextContent, cleanMarks);
    }
    return null;
  }
  return pmNode;
}

function sanitizePastedFragment(fragment, parentName, budget) {
  let changed = false;
  const children = [];
  for (let i = 0; i < fragment.childCount; i += 1) {
    const child = fragment.child(i);
    const nextChild = sanitizePastedNode(child, parentName, budget);
    if (nextChild !== child) changed = true;
    if (nextChild) children.push(nextChild);
  }
  return changed ? Fragment.fromArray(children) : fragment;
}

function budgetSlice(slice, doc, selFrom, selTo, reserveMargin = true, inCode = false) {
  if (slice.size === 0) return slice;
  const surviving = survivingNodeCost(doc, 0, selFrom, selTo, false, true);
  const nonTable = countNonTableSliceCost(slice.content, inCode);
  const hasTable = fragmentHasTableContent(slice.content);
  const nodeMargin = hasTable && reserveMargin ? 4 : 0;
  const tagMargin = hasTable && reserveMargin ? 8 : 0;
  if (surviving.nodes + nonTable.nodes + nodeMargin > MAX_DOC_NODES
    || surviving.tags + nonTable.tags + tagMargin > MAX_HTML_TAGS) {
    return null;
  }
  if (!hasTable) return slice;
  const totalSlice = fragmentBudgetCost(slice.content, inCode);
  if (surviving.cells + totalSlice.cells <= MAX_TABLE_CELLS
    && surviving.nodes + totalSlice.nodes + nodeMargin <= MAX_DOC_NODES
    && surviving.tags + totalSlice.tags + tagMargin <= MAX_HTML_TAGS) {
    return slice;
  }
  const nextContent = sanitizePastedFragment(slice.content, null, {
    remainingCells: Math.max(0, MAX_TABLE_CELLS - surviving.cells),
    remainingNodes: Math.max(0, MAX_DOC_NODES - surviving.nodes - nonTable.nodes - nodeMargin),
    remainingTags: Math.max(0, MAX_HTML_TAGS - surviving.tags - nonTable.tags - tagMargin),
  });
  if (nextContent.childCount === 0) return null;
  if (nextContent === slice.content) return slice;
  const openStart = Math.min(slice.openStart, maxOpenDepth(nextContent, -1));
  const openEnd = Math.min(slice.openEnd, maxOpenDepth(nextContent, 1));
  return new Slice(nextContent, openStart, openEnd);
}

function maxOpenDepth(fragment, side) {
  let depth = 0;
  let cur = fragment;
  while (cur && cur.childCount > 0) {
    const edge = side < 0 ? cur.firstChild : cur.lastChild;
    if (!edge || edge.isLeaf) break;
    depth += 1;
    cur = edge.content;
  }
  return depth;
}

function rebuildTable(table, tablePos, clearPositions, budget, ranges, schema) {
  const plan = planTableLayout(table, budget.remainingCells, budget.remainingNodes, budget.remainingTags);
  if (!plan) return null;
  budget.remainingCells -= plan.totalCells;
  budget.remainingNodes -= plan.totalNodes;
  budget.remainingTags -= plan.totalTags;
  let changed = !plan.unchanged;
  const nextAttrs = clearPositions.has(tablePos) ? { ...table.attrs, id: null } : table.attrs;
  if (nextAttrs !== table.attrs) changed = true;
  const rows = [];
  let rowPos = tablePos + 1;
  let planRowIdx = 0;
  const planRows = plan.unchanged ? null : plan.rows;
  for (let r = 0; r < table.childCount; r += 1) {
    const row = table.child(r);
    const curRowPos = rowPos;
    rowPos += row.nodeSize;
    const plannedRow = planRows ? (planRows[planRowIdx]?.index === r ? planRows[planRowIdx++] : null) : { index: r };
    if (!plannedRow) {
      changed = true;
      ranges.push(curRowPos, row.nodeSize, 0);
      continue;
    }
    let rowChanged = false;
    const cells = [];
    let cellPos = curRowPos + 1;
    let planCellIdx = 0;
    const planCells = plannedRow.cells ?? null;
    for (let i = 0; i < row.childCount; i += 1) {
      const cell = row.child(i);
      const curCellPos = cellPos;
      cellPos += cell.nodeSize;
      const plannedCell = planCells
        ? (planCells[planCellIdx]?.index === i ? planCells[planCellIdx++] : null)
        : { colspan: cell.attrs.colspan, rowspan: cell.attrs.rowspan };
      if (!plannedCell) {
        rowChanged = true;
        ranges.push(curCellPos, cell.nodeSize, 0);
        continue;
      }
      const nextContent = rebuildFragment(cell.content, curCellPos + 1, clearPositions, budget, ranges, schema, false);
      const spanChanged = plannedCell.colspan !== cell.attrs.colspan || plannedCell.rowspan !== cell.attrs.rowspan;
      if (spanChanged || nextContent !== cell.content) {
        rowChanged = true;
        const attrsObj = spanChanged
          ? { ...cell.attrs, colspan: plannedCell.colspan, rowspan: plannedCell.rowspan }
          : cell.attrs;
        cells.push(cell.type.create(attrsObj, nextContent, cell.marks));
      } else {
        cells.push(cell);
      }
    }
    if (rowChanged) {
      changed = true;
      rows.push(row.copy(Fragment.fromArray(cells)));
    } else {
      rows.push(row);
    }
  }
  return changed ? table.type.create(nextAttrs, Fragment.fromArray(rows), table.marks) : table;
}

function rebuildFragment(fragment, parentOffset, clearPositions, budget, ranges, schema, allowEmpty) {
  let changed = false;
  const children = [];
  let offset = parentOffset;
  for (let i = 0; i < fragment.childCount; i += 1) {
    const child = fragment.child(i);
    const pos = offset;
    offset += child.nodeSize;
    if (child.type.name === 'table') {
      const nextTable = rebuildTable(child, pos, clearPositions, budget, ranges, schema);
      if (nextTable === null) {
        changed = true;
        if (!allowEmpty && children.length === 0 && i === fragment.childCount - 1) {
          const fallbackPara = schema.nodes.paragraph.create();
          children.push(fallbackPara);
          ranges.push(pos, child.nodeSize, fallbackPara.nodeSize);
        } else {
          ranges.push(pos, child.nodeSize, 0);
        }
      } else {
        if (nextTable !== child) changed = true;
        children.push(nextTable);
      }
      continue;
    }
    let nextChild = child;
    if (child.childCount > 0) {
      const nextContent = rebuildFragment(child.content, pos + 1, clearPositions, budget, ranges, schema, false);
      if (nextContent !== child.content) {
        nextChild = child.copy(nextContent);
      }
    }
    if (clearPositions.has(pos)) {
      nextChild = nextChild.type.create({ ...nextChild.attrs, id: null }, nextChild.content, nextChild.marks);
    }
    if (nextChild !== child) changed = true;
    children.push(nextChild);
  }
  return changed ? Fragment.fromArray(children) : fragment;
}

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
          const rawAttr = e.getAttribute('data-ox-drawing');
          const p = parseJsonAttr(e, 'data-ox-drawing');
          if (!p) return false;
          const rawSceneCandidate = typeof p.rawScene === 'string'
            ? p.rawScene
            : (rawAttr ? extractJsonObjectMemberRaw(rawAttr, 'scene') : null);
          const { scene, rawScene } = safeDrawingScene(p.scene, rawSceneCandidate);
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
        'data-ox-drawing': stringifyLosslessJson({
          ...n.attrs,
          ...(typeof n.attrs.rawScene === 'string' ? { scene: new RawJson(n.attrs.rawScene) } : {}),
        }),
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
        const cleanupKey = new PluginKey('oxCleanup');
        return [
          history(),
          new Plugin({
            key: cleanupKey,
            props: {
              clipboardSerializer,
              transformPasted(slice) {
                const sanitizedContent = sanitizePastedFragment(slice.content, null, {
                  remainingCells: MAX_TABLE_CELLS,
                  remainingNodes: Infinity,
                  remainingTags: Infinity,
                });
                const openStart = Math.min(slice.openStart, maxOpenDepth(sanitizedContent, -1));
                const openEnd = Math.min(slice.openEnd, maxOpenDepth(sanitizedContent, 1));
                return new Slice(sanitizedContent, openStart, openEnd);
              },
              handlePaste(view, event, slice) {
                if (!slice || slice.size === 0) {
                  event.preventDefault();
                  return true;
                }
                const { from, to, $from } = view.state.selection;
                const targetInCode = Boolean($from.parent.type.spec.code) && Boolean(slice.content.firstChild?.isInline);
                const budgeted = budgetSlice(slice, view.state.doc, from, to, true, targetInCode);
                if (budgeted === slice) return false;
                event.preventDefault();
                if (!budgeted || budgeted.size === 0) return true;
                view.dispatch(
                  view.state.tr
                    .replaceSelection(budgeted)
                    .scrollIntoView()
                    .setMeta('paste', true)
                    .setMeta('uiEvent', 'paste'),
                );
                return true;
              },
              handleDrop(view, event, slice, moved) {
                if (!slice || slice.size === 0) return false;
                // Keep internal moves atomic: let ProseMirror apply the full move,
                // and let filterTransaction reject it intact if the result exceeds limits.
                if (moved) return false;
                const coords = view.posAtCoords({ left: event.clientX, top: event.clientY });
                const targetInCode = Boolean(
                  coords
                  && view.state.doc.resolve(coords.pos).parent.type.spec.code
                  && slice.content.firstChild?.isInline,
                );
                const budgeted = budgetSlice(slice, view.state.doc, 0, 0, true, targetInCode);
                if (budgeted === slice) return false;
                event.preventDefault();
                if (!budgeted || budgeted.size === 0) return true;
                if (!coords) return true;
                const insertPos = dropPoint(view.state.doc, coords.pos, budgeted) ?? coords.pos;
                const tr = view.state.tr;
                if (budgeted.openStart === 0 && budgeted.openEnd === 0 && budgeted.content.childCount === 1) {
                  tr.replaceRangeWith(insertPos, insertPos, budgeted.content.firstChild);
                } else {
                  tr.replaceRange(insertPos, insertPos, budgeted);
                }
                view.focus();
                view.dispatch(tr.setMeta('uiEvent', 'drop'));
                return true;
              },
            },
            filterTransaction(tr, state) {
              if (!tr.docChanged || tr.getMeta(cleanupKey)) return true;
              const afterOverflow = tableCapacityOverflow(tr.doc);
              if (afterOverflow > 0 && afterOverflow > tableCapacityOverflow(state.doc)) {
                return false;
              }
              if (tr.getMeta('uiEvent') === 'drop') {
                const afterInvalid = invalidTableCount(tr.doc);
                if (afterInvalid > 0 && afterInvalid > invalidTableCount(state.doc)) {
                  return false;
                }
              }
              const after = docBudgetCost(tr.doc);
              if (after.cells <= MAX_TABLE_CELLS && after.nodes <= MAX_DOC_NODES && after.tags <= MAX_HTML_TAGS) {
                return true;
              }
              const before = docBudgetCost(state.doc);
              return (after.cells <= MAX_TABLE_CELLS || after.cells <= before.cells)
                && (after.nodes <= MAX_DOC_NODES || after.nodes <= before.nodes)
                && (after.tags <= MAX_HTML_TAGS || after.tags <= before.tags);
            },
            appendTransaction(transactions, oldState, newState) {
              if (!transactions.some((tr) => tr.docChanged)) return null;
              const firstById = new Map();
              let duplicates = null;
              let hasBadTable = false;
              newState.doc.descendants((child, pos) => {
                if (child.type.name === 'table' && !fitsTable(child)) {
                  hasBadTable = true;
                }
                const nodeId = child.attrs?.id;
                if (typeof nodeId !== 'string' || !nodeId) return;
                const first = firstById.get(nodeId);
                if (first === undefined) {
                  firstById.set(nodeId, { pos, type: child.type });
                } else {
                  if (!duplicates) duplicates = new Map();
                  let entries = duplicates.get(nodeId);
                  if (!entries) {
                    entries = new Map([[first.pos, first.type]]);
                    duplicates.set(nodeId, entries);
                  }
                  entries.set(pos, child.type);
                }
              });
              if (!duplicates && !hasBadTable) {
                return null;
              }
              const clearPositions = new Set();
              if (duplicates) {
                const candidates = [];
                oldState.doc.descendants((oldNode, oldPos) => {
                  const oldId = oldNode.attrs?.id;
                  if (typeof oldId !== 'string' || !oldId || !duplicates.has(oldId)) return;
                  candidates.push({ pos: oldPos, id: oldId, type: oldNode.type });
                });
                const survivingPosById = mapSurvivingCandidates(candidates, transactions, duplicates);
                for (const [nodeId, entries] of duplicates) {
                  const keepPos = survivingPosById.get(nodeId) ?? entries.keys().next().value;
                  for (const pos of entries.keys()) {
                    if (pos !== keepPos) clearPositions.add(pos);
                  }
                }
              }
              const ranges = [];
              const nextContent = rebuildFragment(
                newState.doc.content,
                0,
                clearPositions,
                {
                  remainingCells: Infinity,
                  remainingNodes: Infinity,
                  remainingTags: Infinity,
                },
                ranges,
                newState.schema,
                true,
              );
              if (nextContent === newState.doc.content) return null;
              const nextTr = newState.tr.step(
                new ReplaceStep(0, newState.doc.content.size, new Slice(nextContent, 0, 0)),
              );
              nextTr.setMeta(cleanupKey, true);
              const coalesced = coalesceRanges(ranges);
              const selMap = coalesced.length ? new StepMap(coalesced) : StepMap.empty;
              nextTr.setSelection(newState.selection.map(nextTr.doc, selMap));
              return nextTr;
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
