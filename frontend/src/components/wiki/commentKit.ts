/**
 * Comment text: the small Markdown dialect of the composer, its conversion to
 * the HTML subset the server allows in comments, and the way back for editing.
 *
 * Nothing here trusts its input. HTML is only ever built from escaped text,
 * previews are rendered as VNodes, and the server purifies what it stores.
 */
import { h, type InjectionKey, type VNode } from 'vue';
import type { CommentNode } from '@/types/inertia';

export interface MentionRef {
  id: number;
  label: string;
}

export interface CommentDraft {
  text: string;
  mentions: MentionRef[];
}

type Inline =
  | { type: 'text'; value: string }
  | { type: 'break' }
  | { type: 'code'; value: string }
  | { type: 'strong' | 'em'; children: Inline[] }
  | { type: 'link'; href: string; children: Inline[] }
  | { type: 'mention'; id: number; label: string };

export type CommentBlock =
  | { type: 'paragraph'; children: Inline[] }
  | { type: 'list'; ordered: boolean; items: Inline[][] };

/* ───────────────────────────── Parsing ──────────────────────────────── */

const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/gu, '\\$&');

function safeHref(raw: string): string | null {
  const value = raw.trim();
  if (/^https?:\/\/[^\s<>"]+$/iu.test(value)) return value;
  if (/^\/(?!\/)[^\s<>"]*$/u.test(value)) return value;
  if (/^#[\w:.-]+$/u.test(value)) return value;
  return null;
}

function inlineParser(mentions: MentionRef[]) {
  const known = [...mentions].filter((mention) => mention.label.trim()).sort((a, b) => b.label.length - a.label.length);
  const mentionSource = known.length ? `|(?<![\\w@])@(?<mention>${known.map((m) => escapeRegExp(m.label)).join('|')})(?![\\w])` : '';
  const pattern = new RegExp(
    '`(?<code>[^`\\n]+)`' +
      '|\\*\\*(?<strong>[^\\n]+?)\\*\\*' +
      '|(?<![\\w*])\\*(?<em>[^*\\n]+)\\*(?![\\w*])' +
      '|(?<![\\w_])_(?<em2>[^_\\n]+)_(?![\\w_])' +
      '|\\[(?<label>[^\\]\\n]+)\\]\\((?<href>[^)\\s]+)\\)' +
      '|(?<url>https?:\\/\\/[^\\s<>"]+[^\\s<>".,;:!?)\\]])' +
      mentionSource,
    'gu',
  );

  function parse(text: string, depth = 0): Inline[] {
    const out: Inline[] = [];
    const push = (value: string) => {
      if (value) out.push({ type: 'text', value });
    };
    if (depth > 4) {
      push(text);
      return out;
    }
    let last = 0;
    for (const match of text.matchAll(pattern)) {
      const groups = match.groups ?? {};
      const index = match.index ?? 0;
      let node: Inline | null = null;
      if (groups.code !== undefined) node = { type: 'code', value: groups.code };
      else if (groups.strong !== undefined) node = { type: 'strong', children: parse(groups.strong, depth + 1) };
      else if (groups.em !== undefined) node = { type: 'em', children: parse(groups.em, depth + 1) };
      else if (groups.em2 !== undefined) node = { type: 'em', children: parse(groups.em2, depth + 1) };
      else if (groups.label !== undefined && groups.href !== undefined) {
        const href = safeHref(groups.href);
        if (href) node = { type: 'link', href, children: parse(groups.label, depth + 1) };
      } else if (groups.url !== undefined) {
        const href = safeHref(groups.url);
        if (href) node = { type: 'link', href, children: [{ type: 'text', value: groups.url }] };
      } else if (groups.mention !== undefined) {
        const found = known.find((mention) => mention.label === groups.mention);
        if (found) node = { type: 'mention', id: found.id, label: found.label };
      }
      if (!node) continue;
      push(text.slice(last, index));
      out.push(node);
      last = index + match[0].length;
    }
    push(text.slice(last));
    return out;
  }

  return parse;
}

/** Parses composer text into the blocks a comment can hold. */
export function parseComment(source: string, mentions: MentionRef[] = []): CommentBlock[] {
  const parse = inlineParser(mentions);
  const blocks: CommentBlock[] = [];
  let paragraph: string[] = [];
  let list: { ordered: boolean; items: string[] } | null = null;

  const flushParagraph = () => {
    if (paragraph.length === 0) return;
    const children: Inline[] = [];
    paragraph.forEach((line, index) => {
      if (index > 0) children.push({ type: 'break' });
      children.push(...parse(line));
    });
    blocks.push({ type: 'paragraph', children });
    paragraph = [];
  };
  const flushList = () => {
    if (!list) return;
    blocks.push({ type: 'list', ordered: list.ordered, items: list.items.map((item) => parse(item)) });
    list = null;
  };

  for (const raw of source.replace(/\r\n?/gu, '\n').split('\n')) {
    const line = raw.trimEnd();
    const bullet = /^\s{0,3}[-*+]\s+(.*)$/u.exec(line);
    const numbered = /^\s{0,3}\d{1,9}[.)]\s+(.*)$/u.exec(line);
    if (!line.trim()) {
      flushParagraph();
      flushList();
    } else if (bullet || numbered) {
      flushParagraph();
      const ordered = Boolean(numbered);
      if (list && list.ordered !== ordered) flushList();
      list ??= { ordered, items: [] };
      list.items.push((bullet ?? numbered)?.[1] ?? '');
    } else if (list && /^\s{2,}\S/u.test(raw)) {
      // An indented line continues the item above it.
      list.items[list.items.length - 1] += ` ${line.trim()}`;
    } else {
      flushList();
      paragraph.push(line.trimStart());
    }
  }
  flushParagraph();
  flushList();
  return blocks;
}

/* ───────────────────────────── HTML out ─────────────────────────────── */

const escapeHtml = (value: string) =>
  value.replace(/&/gu, '&amp;').replace(/</gu, '&lt;').replace(/>/gu, '&gt;').replace(/"/gu, '&quot;');

function inlineHtml(nodes: Inline[]): string {
  return nodes
    .map((node) => {
      switch (node.type) {
        case 'text':
          return escapeHtml(node.value);
        case 'break':
          return '<br>';
        case 'code':
          return `<code>${escapeHtml(node.value)}</code>`;
        case 'strong':
          return `<strong>${inlineHtml(node.children)}</strong>`;
        case 'em':
          return `<em>${inlineHtml(node.children)}</em>`;
        case 'link':
          return `<a href="${escapeHtml(node.href)}">${inlineHtml(node.children)}</a>`;
        case 'mention':
          return `<a data-mention-user-id="${Math.trunc(node.id)}">@${escapeHtml(node.label)}</a>`;
      }
    })
    .join('');
}

/** The comment as the HTML subset the server stores (it purifies it again). */
export function commentHtml(blocks: CommentBlock[]): string {
  return blocks
    .map((block) => {
      if (block.type === 'paragraph') return `<p>${inlineHtml(block.children)}</p>`;
      const tag = block.ordered ? 'ol' : 'ul';
      return `<${tag}>${block.items.map((item) => `<li>${inlineHtml(item)}</li>`).join('')}</${tag}>`;
    })
    .join('');
}

/* ───────────────────────────── Preview ──────────────────────────────── */

function inlineNodes(nodes: Inline[]): (VNode | string)[] {
  return nodes.map((node) => {
    switch (node.type) {
      case 'text':
        return node.value;
      case 'break':
        return h('br');
      case 'code':
        return h('code', node.value);
      case 'strong':
        return h('strong', inlineNodes(node.children));
      case 'em':
        return h('em', inlineNodes(node.children));
      case 'link':
        return h('a', { href: node.href, target: '_blank', rel: 'noopener noreferrer nofollow' }, inlineNodes(node.children));
      case 'mention':
        return h('a', { 'data-mention-user-id': String(node.id) }, `@${node.label}`);
    }
  });
}

/** VNodes for the composer preview: no HTML string is ever injected. */
export function commentNodes(blocks: CommentBlock[]): VNode[] {
  return blocks.map((block) => {
    if (block.type === 'paragraph') return h('p', inlineNodes(block.children));
    return h(
      block.ordered ? 'ol' : 'ul',
      block.items.map((item) => h('li', inlineNodes(item))),
    );
  });
}

/* ───────────────────────────── HTML in ──────────────────────────────── */

/** Turns a stored comment back into composer text for editing. */
export function commentDraft(html: string): CommentDraft {
  const mentions = new Map<number, MentionRef>();
  // A parsed document is inert: nothing in it loads or runs.
  const body = new DOMParser().parseFromString(html, 'text/html').body;

  function inline(node: Node): string {
    if (node.nodeType === Node.TEXT_NODE) return (node.textContent ?? '').replace(/\s+/gu, ' ');
    if (!(node instanceof Element)) return '';
    const inner = () => [...node.childNodes].map(inline).join('');
    switch (node.tagName) {
      case 'BR':
        return '\n';
      case 'STRONG':
      case 'B':
        return `**${inner().trim()}**`;
      case 'EM':
      case 'I':
        return `*${inner().trim()}*`;
      case 'CODE':
        return `\`${node.textContent ?? ''}\``;
      case 'A': {
        const text = (node.textContent ?? '').trim();
        const userId = Number(node.getAttribute('data-mention-user-id'));
        if (node.hasAttribute('data-mention-user-id') && Number.isInteger(userId) && userId >= 0) {
          const label = text.replace(/^@/u, '');
          if (!label) return '';
          mentions.set(userId, { id: userId, label });
          return `@${label}`;
        }
        const href = safeHref(node.getAttribute('href') ?? '');
        if (!href) return inner();
        return text === href ? href : `[${inner().trim()}](${href})`;
      }
      default:
        return inner();
    }
  }

  function block(node: Node, out: string[]): void {
    if (node.nodeType === Node.TEXT_NODE) {
      const text = (node.textContent ?? '').trim();
      if (text) out.push(text);
      return;
    }
    if (!(node instanceof Element)) return;
    if (node.tagName === 'UL' || node.tagName === 'OL') {
      const ordered = node.tagName === 'OL';
      const items = [...node.children]
        .filter((child) => child.tagName === 'LI')
        .map((child, index) => `${ordered ? `${index + 1}.` : '-'} ${inline(child).trim().replace(/\n+/gu, ' ')}`);
      if (items.length) out.push(items.join('\n'));
      return;
    }
    if (node.tagName === 'P') {
      const text = inline(node)
        .split('\n')
        .map((line) => line.trim())
        .join('\n')
        .trim();
      if (text) out.push(text);
      return;
    }
    if ([...node.children].some((child) => ['P', 'UL', 'OL', 'DIV'].includes(child.tagName))) {
      for (const child of node.childNodes) block(child, out);
      return;
    }
    const text = inline(node).trim();
    if (text) out.push(text);
  }

  const parts: string[] = [];
  for (const child of body.childNodes) block(child, parts);
  return { text: parts.join('\n\n'), mentions: [...mentions.values()] };
}

/* ───────────────────────────── Thread actions ───────────────────────── */

/** What a comment in the thread can ask of the list that owns it. */
export interface CommentActions {
  canCreate: boolean;
  reply(parent: CommentNode, html: string): Promise<boolean>;
  edit(comment: CommentNode, html: string): Promise<boolean>;
  archive(comment: CommentNode, archived: boolean): Promise<boolean>;
  remove(comment: CommentNode): void;
  copyLink(comment: CommentNode): void;
}

export const COMMENT_ACTIONS: InjectionKey<CommentActions> = Symbol('oxshelf-comment-actions');

/** Look of comment bodies: the article type scale, one step smaller. */
export const commentBodyClass =
  'ox-prose text-[0.875rem]! leading-relaxed! [&_a[data-mention-user-id]]:rounded-sm [&_a[data-mention-user-id]]:bg-primary/10 [&_a[data-mention-user-id]]:px-1 [&_a[data-mention-user-id]]:py-px [&_a[data-mention-user-id]]:font-medium [&_a[data-mention-user-id]]:text-primary [&_a[data-mention-user-id]]:no-underline! [&_ol]:my-2! [&_p]:my-2! [&_ul]:my-2!';
