/**
 * Shared pieces of the block editor: wire types, response validation, the
 * lossless request helper, floating-menu placement, link helpers and the
 * block command catalogue used by the toolbar and the slash menu.
 */
import { onBeforeUnmount, ref, type Component, type InjectionKey, type Ref } from 'vue';
import type { Editor } from '@tiptap/core';
import { useEventListener } from '@vueuse/core';
import {
  FileInput,
  Heading1,
  Heading2,
  Heading3,
  Image as ImageIcon,
  Info,
  List,
  ListCollapse,
  ListOrdered,
  ListTodo,
  Minus,
  PenTool,
  Pilcrow,
  Shapes,
  SquareCode,
  Table as TableIcon,
  TextQuote,
  Workflow,
} from 'lucide-vue-next';
import { parseLosslessJson, safeUrl, stringifyLosslessJson } from '@/editor-schema.js';
import { getCsrfToken, mountUrl } from '@/lib/utils';
import { insertTable } from './tableCommands';

/* ───────────────────────────── Wire types ───────────────────────────── */

export type EditorMode = 'blocks' | 'markdown';

export interface WireMark {
  type: string;
  attrs?: Record<string, unknown>;
}

export interface WireNode {
  type: string;
  attrs?: Record<string, unknown>;
  content?: WireNode[];
  marks?: WireMark[];
  text?: string;
}

export interface EditorTag {
  name: string;
  value: string;
}

export interface StaleDraft {
  title: string;
  doc: WireNode;
  raw_markdown?: string | null;
  raw_html?: string | null;
  base_revision_count?: number | null;
  draft_generation: number;
  lossless: boolean;
  conversion_warnings: string[];
}

/** `GET /ajax/pages/{id}/doc` */
export interface EditorPageState {
  name: string;
  editor: string;
  doc: WireNode;
  revision_count: number;
  draft_generation: number;
  page_url: string;
  raw_markdown: string | null;
  lossless: boolean;
  conversion_warnings: string[];
  draft_mode?: EditorMode;
  draft: boolean;
  has_private_draft: boolean;
  private_draft_stale: boolean;
  stale_draft: StaleDraft | null;
  tags: EditorTag[];
  template: boolean;
  can_manage_templates: boolean;
  html_draft: boolean;
  draft_has_conversion_loss: boolean;
  markdown_has_scene_loss: boolean;
  draft_has_block_only_scene: boolean;
  published_markdown: string | null;
}

/** `screen` prop of `Wiki/PageEdit` for a signed-in author. */
export interface EditorScreen {
  id: number;
  name: string;
  draft: boolean;
  template: boolean;
  mode: string;
  editor_variant: string;
  book_id: number;
  book_name: string;
  book_url: string;
  cancel_url: string;
  delete_url: string | null;
  tags: EditorTag[];
  can_change_editor: boolean;
  can_template: boolean;
}

export interface DocStats {
  words: number;
  characters: number;
  minutes: number;
}

export interface OutlineItem {
  text: string;
  level: number;
  /** Document position of the heading in the block editor, when known. */
  pos: number | null;
}

/* ───────────────────────────── Validation ───────────────────────────── */

const validCounter = (value: unknown): value is number =>
  typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === 'object' && !Array.isArray(value);

const isStringList = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === 'string');

export function validDocNode(node: unknown, depth = 0): node is WireNode {
  if (depth > 34 || !isRecord(node)) return false;
  if (typeof node.type !== 'string' || !node.type) return false;
  if (node.attrs !== undefined && !isRecord(node.attrs)) return false;
  if (node.text !== undefined && typeof node.text !== 'string') return false;
  if (
    node.marks !== undefined &&
    (!Array.isArray(node.marks) ||
      !node.marks.every((mark) => isRecord(mark) && typeof mark.type === 'string'))
  ) {
    return false;
  }
  if (
    node.content !== undefined &&
    (!Array.isArray(node.content) || !node.content.every((child) => validDocNode(child, depth + 1)))
  ) {
    return false;
  }
  return true;
}

function validStaleDraft(stale: unknown): boolean {
  if (stale == null) return true;
  if (!isRecord(stale)) return false;
  if (typeof stale.title !== 'string') return false;
  if (!validDocNode(stale.doc) || stale.doc.type !== 'doc') return false;
  if (stale.base_revision_count != null && !validCounter(stale.base_revision_count)) return false;
  if (!validCounter(stale.draft_generation)) return false;
  if (typeof stale.lossless !== 'boolean') return false;
  if (!isStringList(stale.conversion_warnings)) return false;
  if (stale.raw_markdown != null && typeof stale.raw_markdown !== 'string') return false;
  if (stale.raw_html != null && typeof stale.raw_html !== 'string') return false;
  return true;
}

export function validSameOriginUrl(raw: unknown): raw is string {
  if (typeof raw !== 'string') return false;
  const trimmed = raw.trim();
  if (!trimmed) return false;
  try {
    const url = new URL(trimmed, window.location.href);
    return (
      (url.protocol === 'http:' || url.protocol === 'https:') &&
      url.origin === window.location.origin &&
      !url.username &&
      !url.password &&
      url.pathname.startsWith('/') &&
      !url.pathname.startsWith('//')
    );
  } catch {
    return false;
  }
}

export function validPageState(page: unknown, effectiveMode: EditorMode): page is EditorPageState {
  if (!isRecord(page)) return false;
  if (typeof page.name !== 'string' || typeof page.editor !== 'string') return false;
  if (!validCounter(page.revision_count) || !validCounter(page.draft_generation)) return false;
  if (!validSameOriginUrl(page.page_url)) return false;
  if (typeof page.lossless !== 'boolean') return false;
  if (!isStringList(page.conversion_warnings)) return false;
  if (!validDocNode(page.doc) || page.doc.type !== 'doc') return false;
  if (page.draft_mode !== undefined && page.draft_mode !== 'blocks' && page.draft_mode !== 'markdown') {
    return false;
  }
  const requiresMarkdown = page.editor === 'markdown' || effectiveMode === 'markdown';
  if (requiresMarkdown && typeof page.raw_markdown !== 'string') return false;
  return validStaleDraft(page.stale_draft);
}

export function isCounter(value: unknown): value is number {
  return validCounter(value);
}

export function stringList(value: unknown): string[] | null {
  return isStringList(value) ? value : null;
}

/** `{{@12}}` or `{{@12#section}}` body (without the braces). */
export function validIncludeTarget(input: string): boolean {
  if (!input || input.length + 5 > 512) return false;
  const hash = input.indexOf('#');
  const page = hash === -1 ? input : input.slice(0, hash);
  const section = hash === -1 ? null : input.slice(hash + 1);
  if (!/^\d+$/u.test(page)) return false;
  const id = BigInt(page);
  if (id < 1n || id > 18446744073709551615n) return false;
  return section === null || /^[A-Za-z][A-Za-z0-9_.:-]{0,254}$/u.test(section);
}

/* ───────────────────────────── Requests ─────────────────────────────── */

export class EditorRequestError extends Error {
  data: Record<string, unknown>;
  status: number;

  constructor(message: string, status: number, data: Record<string, unknown>) {
    super(message);
    this.name = 'EditorRequestError';
    this.status = status;
    this.data = data;
  }
}

export function errorCode(error: unknown): string {
  return error instanceof EditorRequestError && typeof error.data.code === 'string'
    ? error.data.code
    : '';
}

export function errorMessage(error: unknown, fallback = 'Something went wrong.'): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * JSON request for `/ajax/pages/{id}/doc*` and `/ajax/editor/*`. Bodies are
 * written and read with the lossless codec so drawing scenes survive a round
 * trip byte for byte.
 */
export async function editorRequest<T = Record<string, unknown>>(
  path: string,
  options: { method?: string; body?: unknown; signal?: AbortSignal } = {},
): Promise<T> {
  const headers: Record<string, string> = {
    Accept: 'application/json',
    'X-Requested-With': 'XMLHttpRequest',
  };
  let body: string | undefined;
  if (options.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    headers['X-CSRF-Token'] = getCsrfToken();
    body = stringifyLosslessJson(options.body);
  }
  const response = await fetch(mountUrl(path), {
    method: options.method ?? 'GET',
    headers,
    body,
    signal: options.signal,
    cache: 'no-store',
    credentials: 'same-origin',
  });
  let text = '';
  try {
    text = await response.text();
  } catch (cause) {
    if (response.ok) throw Object.assign(new Error('Failed to read the editor response.'), { cause });
  }
  let data: unknown = null;
  if (text) {
    try {
      data = parseLosslessJson(text);
    } catch (cause) {
      if (response.ok) throw Object.assign(new Error('The editor received an invalid response.'), { cause });
    }
  }
  if (!response.ok) {
    const info = isRecord(data) ? data : {};
    const message =
      (typeof info.error === 'string' && info.error) ||
      (typeof info.message === 'string' && info.message) ||
      (response.status === 403
        ? 'You do not have permission to do that.'
        : response.status === 413
          ? 'This page is too large to save.'
          : 'The editor request failed.');
    throw new EditorRequestError(message, response.status, info);
  }
  if (!isRecord(data)) throw new Error('The editor received an empty response.');
  return data as T;
}

/* ───────────────────────────── Floating UI ──────────────────────────── */

export interface AnchorRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
}

export interface FloatingOptions {
  /** Preferred side of the anchor. Flips when there is no room. */
  side?: 'top' | 'bottom';
  align?: 'start' | 'center';
  gap?: number;
  /** Space kept free at the top of the viewport for the sticky bars. */
  minTop?: number;
}

/** Height of the app bar plus the formatting toolbar. */
export const EDITOR_CHROME_HEIGHT = 100;

/**
 * Positions a `position: fixed` element next to an anchor rectangle in
 * viewport coordinates. Returns an object for `:style`, which Vue applies
 * through the CSSOM (allowed under `style-src-attr 'none'`).
 */
export function useFloating(
  element: Ref<HTMLElement | null>,
  anchor: () => AnchorRect | null,
  options: FloatingOptions = {},
) {
  const style = ref<{ left: string; top: string }>({ left: '0px', top: '-9999px' });
  const placed = ref(false);
  const side = ref<'top' | 'bottom'>(options.side ?? 'bottom');
  let frame = 0;

  function update(): void {
    const el = element.value;
    const rect = el ? anchor() : null;
    if (!el || !rect) {
      placed.value = false;
      return;
    }
    const gap = options.gap ?? 8;
    const margin = 8;
    const minTop = options.minTop ?? margin;
    const width = el.offsetWidth;
    const height = el.offsetHeight;
    const viewportWidth = document.documentElement.clientWidth;
    const viewportHeight = window.innerHeight;

    const roomAbove = rect.top - gap - height >= minTop;
    const roomBelow = rect.bottom + gap + height <= viewportHeight - margin;
    let next: 'top' | 'bottom' = options.side ?? 'bottom';
    if (next === 'top' && !roomAbove && roomBelow) next = 'bottom';
    else if (next === 'bottom' && !roomBelow && roomAbove) next = 'top';

    let top = next === 'top' ? rect.top - gap - height : rect.bottom + gap;
    top = Math.min(Math.max(top, minTop), Math.max(minTop, viewportHeight - margin - height));

    let left = options.align === 'center' ? (rect.left + rect.right) / 2 - width / 2 : rect.left;
    left = Math.min(Math.max(left, margin), Math.max(margin, viewportWidth - margin - width));

    side.value = next;
    style.value = { left: `${Math.round(left)}px`, top: `${Math.round(top)}px` };
    placed.value = true;
  }

  function schedule(): void {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(update);
  }

  useEventListener(window, 'scroll', schedule, { capture: true, passive: true });
  useEventListener(window, 'resize', schedule, { passive: true });
  onBeforeUnmount(() => cancelAnimationFrame(frame));

  return { style, placed, side, update, schedule };
}

/** Viewport rectangle of a document range, or `null` while the view is busy. */
export function rangeRect(editor: Editor, from: number, to = from): AnchorRect | null {
  try {
    const size = editor.state.doc.content.size;
    const start = editor.view.coordsAtPos(Math.min(Math.max(from, 0), size));
    const end = to === from ? start : editor.view.coordsAtPos(Math.min(Math.max(to, 0), size), -1);
    return {
      left: Math.min(start.left, end.left),
      right: Math.max(start.right, end.right),
      top: Math.min(start.top, end.top),
      bottom: Math.max(start.bottom, end.bottom),
    };
  } catch {
    return null;
  }
}

/* ───────────────────────────── Links ────────────────────────────────── */

/** Accepts what people type (`example.com`, `/books/x`, `#top`) and returns a safe href. */
export function normalizeLink(input: string): string | null {
  const value = input.trim();
  if (!value) return null;
  const direct = safeUrl(value, true);
  if (direct) return direct;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value)) return null;
  return safeUrl(`https://${value}`, true);
}

export function currentLink(editor: Editor): string {
  const href = editor.getAttributes('link').href;
  return typeof href === 'string' ? href : '';
}

export function applyLink(editor: Editor, href: string): boolean {
  const { empty } = editor.state.selection;
  if (empty && editor.isActive('link')) {
    return editor.chain().focus().extendMarkRange('link').setMark('link', { href }).run();
  }
  if (empty) {
    return editor
      .chain()
      .focus()
      .insertContent({ type: 'text', text: href, marks: [{ type: 'link', attrs: { href } }] })
      .run();
  }
  return editor.chain().focus().setMark('link', { href }).run();
}

export function removeLink(editor: Editor): boolean {
  return editor.chain().focus().extendMarkRange('link').unsetMark('link').run();
}

/* ───────────────────────────── Commands ─────────────────────────────── */

export interface PickedImage {
  src: string;
  alt: string;
}

/** Services the editor shell offers to commands and node views. */
export interface EditorHost {
  pickImage(onPick: (image: PickedImage) => void): void;
  pickIncludeTarget(onPick: (target: string) => void): void;
  drawioEnabled: boolean;
}

export const OX_EDITOR_HOST: InjectionKey<EditorHost> = Symbol('oxshelf-editor-host');

export interface TextRange {
  from: number;
  to: number;
}

export type CommandGroup = 'Text' | 'Lists' | 'Blocks' | 'Media';

export interface BlockCommand {
  id: string;
  label: string;
  description: string;
  icon: Component;
  group: CommandGroup;
  keywords: string;
  /** Markdown shorthand shown as a hint. */
  hint?: string;
  /** Offered in the toolbar's block-type menu (converts the current block). */
  turnInto?: boolean;
  /** Offered in the toolbar's insert menu. */
  insert?: boolean;
  isActive?: (editor: Editor) => boolean;
  available?: (host: EditorHost) => boolean;
  run: (editor: Editor, range: TextRange | null, host: EditorHost) => void;
}

const LISTS: ReadonlyArray<readonly [list: string, item: string]> = [
  ['bulletList', 'listItem'],
  ['orderedList', 'listItem'],
  ['taskList', 'taskItem'],
];

function chainAt(editor: Editor, range: TextRange | null) {
  const chain = editor.chain().focus();
  if (range) chain.deleteRange(range);
  return chain;
}

function setBlock(type: string, attrs?: Record<string, unknown>) {
  return (editor: Editor, range: TextRange | null) => {
    chainAt(editor, range).setNode(type, attrs).run();
  };
}

function toggleList(list: string, item: string) {
  return (editor: Editor, range: TextRange | null) => {
    const chain = chainAt(editor, range);
    if (editor.isActive(list)) {
      // Typing "/bullet" inside a bullet list only clears the trigger.
      if (!range) chain.liftListItem(item);
      chain.run();
      return;
    }
    for (const [otherList, otherItem] of LISTS) {
      if (otherList !== list && editor.isActive(otherList)) chain.liftListItem(otherItem);
    }
    chain.wrapInList(list).run();
  };
}

function toggleWrap(type: string, attrs?: Record<string, unknown>) {
  return (editor: Editor, range: TextRange | null) => {
    const chain = chainAt(editor, range);
    if (editor.isActive(type) && !range) chain.lift(type).run();
    else chain.wrapIn(type, attrs).run();
  };
}

function insertBlock(content: () => Record<string, unknown> | Record<string, unknown>[]) {
  return (editor: Editor, range: TextRange | null) => {
    chainAt(editor, range).insertContent(content()).run();
  };
}

export const BLOCK_COMMANDS: BlockCommand[] = [
  {
    id: 'paragraph',
    label: 'Text',
    description: 'Plain paragraph',
    icon: Pilcrow,
    group: 'Text',
    keywords: 'paragraph text plain body',
    turnInto: true,
    isActive: (editor) =>
      editor.isActive('paragraph') &&
      !LISTS.some(([list]) => editor.isActive(list)) &&
      !editor.isActive('blockquote'),
    run: setBlock('paragraph'),
  },
  {
    id: 'heading-1',
    label: 'Heading 1',
    description: 'Large section heading',
    icon: Heading1,
    group: 'Text',
    keywords: 'h1 title heading one',
    hint: '#',
    turnInto: true,
    isActive: (editor) => editor.isActive('heading', { level: 1 }),
    run: setBlock('heading', { level: 1 }),
  },
  {
    id: 'heading-2',
    label: 'Heading 2',
    description: 'Medium section heading',
    icon: Heading2,
    group: 'Text',
    keywords: 'h2 subtitle heading two',
    hint: '##',
    turnInto: true,
    isActive: (editor) => editor.isActive('heading', { level: 2 }),
    run: setBlock('heading', { level: 2 }),
  },
  {
    id: 'heading-3',
    label: 'Heading 3',
    description: 'Small section heading',
    icon: Heading3,
    group: 'Text',
    keywords: 'h3 heading three',
    hint: '###',
    turnInto: true,
    isActive: (editor) => editor.isActive('heading', { level: 3 }),
    run: setBlock('heading', { level: 3 }),
  },
  {
    id: 'bullet-list',
    label: 'Bullet list',
    description: 'Simple unordered list',
    icon: List,
    group: 'Lists',
    keywords: 'bullet unordered list ul',
    hint: '-',
    turnInto: true,
    isActive: (editor) => editor.isActive('bulletList'),
    run: toggleList('bulletList', 'listItem'),
  },
  {
    id: 'ordered-list',
    label: 'Numbered list',
    description: 'List with numbering',
    icon: ListOrdered,
    group: 'Lists',
    keywords: 'numbered ordered list ol',
    hint: '1.',
    turnInto: true,
    isActive: (editor) => editor.isActive('orderedList'),
    run: toggleList('orderedList', 'listItem'),
  },
  {
    id: 'task-list',
    label: 'Checklist',
    description: 'Track tasks with checkboxes',
    icon: ListTodo,
    group: 'Lists',
    keywords: 'todo task check checklist checkbox',
    hint: '- [ ]',
    turnInto: true,
    isActive: (editor) => editor.isActive('taskList'),
    run: toggleList('taskList', 'taskItem'),
  },
  {
    id: 'blockquote',
    label: 'Quote',
    description: 'Set a passage apart',
    icon: TextQuote,
    group: 'Blocks',
    keywords: 'quote blockquote citation',
    hint: '>',
    turnInto: true,
    isActive: (editor) => editor.isActive('blockquote'),
    run: toggleWrap('blockquote'),
  },
  {
    id: 'code-block',
    label: 'Code block',
    description: 'Code with syntax highlighting',
    icon: SquareCode,
    group: 'Blocks',
    keywords: 'code snippet pre fenced',
    hint: '```',
    turnInto: true,
    isActive: (editor) => editor.isActive('codeBlock'),
    run: setBlock('codeBlock'),
  },
  {
    id: 'callout',
    label: 'Callout',
    description: 'Highlight a note or a warning',
    icon: Info,
    group: 'Blocks',
    keywords: 'callout note info warning tip alert admonition',
    turnInto: true,
    insert: true,
    isActive: (editor) => editor.isActive('callout'),
    run: toggleWrap('callout', { kind: 'info' }),
  },
  {
    id: 'details',
    label: 'Details',
    description: 'Collapsible section',
    icon: ListCollapse,
    group: 'Blocks',
    keywords: 'details collapsible toggle accordion summary spoiler',
    turnInto: true,
    insert: true,
    isActive: (editor) => editor.isActive('details'),
    run: toggleWrap('details', { summary: '', open: false }),
  },
  {
    id: 'table',
    label: 'Table',
    description: 'Three by three, with a header row',
    icon: TableIcon,
    group: 'Blocks',
    keywords: 'table grid rows columns',
    insert: true,
    run: (editor, range) => {
      if (range) editor.chain().focus().deleteRange(range).run();
      insertTable(editor, 3, 3);
    },
  },
  {
    id: 'divider',
    label: 'Divider',
    description: 'Horizontal rule between sections',
    icon: Minus,
    group: 'Blocks',
    keywords: 'divider horizontal rule hr line separator',
    hint: '---',
    insert: true,
    run: insertBlock(() => [{ type: 'horizontalRule' }, { type: 'paragraph' }]),
  },
  {
    id: 'image',
    label: 'Image',
    description: 'Pick or upload from the gallery',
    icon: ImageIcon,
    group: 'Media',
    keywords: 'image picture photo gallery upload media',
    insert: true,
    run: (editor, range, host) => {
      if (range) editor.chain().focus().deleteRange(range).run();
      host.pickImage(({ src, alt }) => {
        editor
          .chain()
          .focus()
          .insertContent({ type: 'blockImage', attrs: { src, alt: alt || null } })
          .run();
      });
    },
  },
  {
    id: 'mermaid',
    label: 'Mermaid diagram',
    description: 'Flowcharts and sequences from text',
    icon: Workflow,
    group: 'Media',
    keywords: 'mermaid diagram flowchart sequence chart graph',
    insert: true,
    run: insertBlock(() => ({
      type: 'mermaid',
      attrs: { code: 'flowchart LR\n  A[Start] --> B[Finish]' },
    })),
  },
  {
    id: 'drawing',
    label: 'Drawing',
    description: 'Excalidraw sketch placeholder',
    icon: PenTool,
    group: 'Media',
    keywords: 'drawing excalidraw sketch whiteboard',
    insert: true,
    run: insertBlock(() => ({ type: 'drawing', attrs: { kind: 'excalidraw' } })),
  },
  {
    id: 'drawio',
    label: 'Draw.io diagram',
    description: 'Diagram placeholder for draw.io',
    icon: Shapes,
    group: 'Media',
    keywords: 'drawio diagram diagrams.net',
    insert: true,
    available: (host) => host.drawioEnabled,
    run: insertBlock(() => ({ type: 'drawing', attrs: { kind: 'drawio' } })),
  },
  {
    id: 'include',
    label: 'Include page',
    description: 'Embed the content of another page',
    icon: FileInput,
    group: 'Media',
    keywords: 'include embed transclude page reuse',
    insert: true,
    run: (editor, range, host) => {
      if (range) editor.chain().focus().deleteRange(range).run();
      host.pickIncludeTarget((target) => {
        editor
          .chain()
          .focus()
          .insertContent([{ type: 'includeTag', attrs: { target } }, { type: 'text', text: ' ' }])
          .run();
      });
    },
  },
];

export const COMMAND_GROUPS: CommandGroup[] = ['Text', 'Lists', 'Blocks', 'Media'];

export function availableCommands(host: EditorHost): BlockCommand[] {
  return BLOCK_COMMANDS.filter((command) => !command.available || command.available(host));
}

export function filterCommands(commands: BlockCommand[], query: string): BlockCommand[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return commands;
  const starts: BlockCommand[] = [];
  const contains: BlockCommand[] = [];
  for (const command of commands) {
    const label = command.label.toLowerCase();
    if (label.startsWith(needle)) starts.push(command);
    else if (label.includes(needle) || command.keywords.includes(needle)) contains.push(command);
  }
  return [...starts, ...contains];
}

/* ───────────────────────────── Document facts ───────────────────────── */

export function textStats(text: string): DocStats {
  const words = text.trim() ? text.trim().split(/\s+/u).length : 0;
  return { words, characters: text.length, minutes: words === 0 ? 0 : Math.max(1, Math.round(words / 220)) };
}

export function markdownOutline(markdown: string): OutlineItem[] {
  const items: OutlineItem[] = [];
  let fenced = false;
  for (const line of markdown.split('\n')) {
    if (/^\s*(```|~~~)/u.test(line)) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const match = /^(#{1,6})\s+(.+?)\s*#*\s*$/u.exec(line);
    if (match) items.push({ text: match[2], level: match[1].length, pos: null });
  }
  return items;
}

/** Shared look of the small icon buttons in the toolbar and floating menus. */
export const toolButtonClass =
  'inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-40 aria-pressed:bg-primary/10 aria-pressed:text-primary [&_svg]:size-4 [&_svg]:shrink-0';
