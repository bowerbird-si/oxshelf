<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue';
import { router } from '@inertiajs/vue3';
import { useEventListener } from '@vueuse/core';
import { Check, Copy } from 'lucide-vue-next';
import { Skeleton } from '@/components/ui';
import { renderMermaidSvg } from '@/lib/mermaid';
import { apiJson, cn } from '@/lib/utils';
import { STATUS_LABELS, statusTone, type HoverPreview } from './types';

/**
 * The rendered article. `html` is the page body after the server's HTML
 * purifier; this component only adds behaviour on top of it: a header bar,
 * copy button and lazily loaded syntax colours on code, sideways scrolling
 * for wide tables, lazily drawn Mermaid diagrams and preview cards on links.
 */
const props = defineProps<{
  /** Server-sanitized HTML. Never pass anything else. */
  html: string;
  wide?: boolean;
}>();

const root = ref<HTMLElement | null>(null);

/* ── Code blocks ── */

interface CodeBlock {
  key: number;
  /** Where the tools are teleported: the header bar, or the frame itself. */
  mount: HTMLElement;
  pre: HTMLElement;
  code: HTMLElement | null;
  language: string;
  label: string;
  copied: boolean;
}

const codeBlocks = ref<CodeBlock[]>([]);
let blockSequence = 0;
const copyTimers = new Map<number, ReturnType<typeof setTimeout>>();

const MERMAID = 'pre.ox-mermaid, pre[data-ox-mermaid]';

/** Display names for the fence names people actually type. */
const LANGUAGE_LABELS: Record<string, string> = {
  bash: 'Bash',
  c: 'C',
  console: 'Console',
  cpp: 'C++',
  cs: 'C#',
  csharp: 'C#',
  css: 'CSS',
  diff: 'Diff',
  docker: 'Dockerfile',
  dockerfile: 'Dockerfile',
  go: 'Go',
  graphql: 'GraphQL',
  html: 'HTML',
  ini: 'INI',
  java: 'Java',
  javascript: 'JavaScript',
  js: 'JavaScript',
  json: 'JSON',
  jsx: 'JSX',
  kotlin: 'Kotlin',
  markdown: 'Markdown',
  md: 'Markdown',
  php: 'PHP',
  plaintext: 'Plain text',
  py: 'Python',
  python: 'Python',
  rb: 'Ruby',
  rs: 'Rust',
  ruby: 'Ruby',
  rust: 'Rust',
  scss: 'SCSS',
  sh: 'Shell',
  shell: 'Shell',
  sql: 'SQL',
  swift: 'Swift',
  text: 'Plain text',
  toml: 'TOML',
  ts: 'TypeScript',
  tsx: 'TSX',
  typescript: 'TypeScript',
  txt: 'Plain text',
  xml: 'XML',
  yaml: 'YAML',
  yml: 'YAML',
  zsh: 'Shell',
};
const PLAIN_LANGUAGES = new Set(['plaintext', 'text', 'txt', 'nohighlight']);

function isMermaid(pre: HTMLElement): boolean {
  return pre.matches(MERMAID) || Boolean(pre.querySelector(':scope > code.language-mermaid'));
}

function languageOf(code: Element | null): string {
  const name = [...(code?.classList ?? [])].find((item) => item.startsWith('language-'))?.slice(9) ?? '';
  return /^[\w+#.-]{1,24}$/u.test(name) ? name.toLowerCase() : '';
}

function frameCode(container: HTMLElement): void {
  const next: CodeBlock[] = [];
  for (const pre of container.querySelectorAll<HTMLElement>('pre')) {
    if (isMermaid(pre) || pre.parentElement?.hasAttribute('data-ox-code-frame')) continue;
    const code = pre.querySelector<HTMLElement>(':scope > code');
    const language = languageOf(code);
    const frame = document.createElement('div');
    frame.setAttribute('data-ox-code-frame', '');
    frame.className = 'group/code';
    pre.before(frame);
    let mount = frame;
    if (language) {
      // A named language earns a header bar; the frame then owns the border.
      frame.setAttribute('data-framed', '');
      mount = document.createElement('div');
      mount.setAttribute('data-ox-code-tools', '');
      mount.className = 'flex h-9 items-center justify-between gap-2 border-b pr-1.5 pl-3.5 select-none';
      frame.append(mount);
    }
    frame.append(pre);
    next.push({
      key: ++blockSequence,
      mount,
      pre,
      code,
      language,
      label: LANGUAGE_LABELS[language] ?? language,
      copied: false,
    });
  }
  codeBlocks.value = next;
}

/* ── Syntax colours ── */

interface HastNode {
  type: string;
  value?: string;
  properties?: { className?: unknown };
  children?: HastNode[];
}

/** Builds the highlighted tree with DOM calls only: text nodes and classed spans. */
function appendHast(nodes: HastNode[], parent: Node): void {
  for (const node of nodes) {
    if (node.type === 'text') {
      parent.appendChild(document.createTextNode(node.value ?? ''));
    } else if (node.type === 'element') {
      const span = document.createElement('span');
      const names = Array.isArray(node.properties?.className) ? node.properties.className : [];
      const classes = names.filter((name): name is string => typeof name === 'string' && /^[\w-]+$/u.test(name));
      if (classes.length) span.className = classes.join(' ');
      appendHast(node.children ?? [], span);
      parent.appendChild(span);
    }
  }
}

let highlightRun = 0;

/**
 * Colours the blocks that name a language. The highlighter is fetched only
 * when the page has such a block, so a page of prose never downloads it.
 */
async function highlightCode(blocks: CodeBlock[]): Promise<void> {
  const run = ++highlightRun;
  const targets = blocks.filter(
    (block) => block.code && block.language && !PLAIN_LANGUAGES.has(block.language) && block.code.childElementCount === 0,
  );
  if (targets.length === 0) return;
  try {
    const { common, createLowlight } = await import('lowlight');
    if (run !== highlightRun) return;
    const lowlight = createLowlight(common);
    for (const { code, language } of targets) {
      if (!code || !code.isConnected || code.childElementCount > 0) continue;
      const source = code.textContent ?? '';
      if (!source || source.length > 64_000 || !lowlight.registered(language)) continue;
      const fragment = document.createDocumentFragment();
      appendHast(lowlight.highlight(language, source).children as HastNode[], fragment);
      // Colour only: the text itself must come through unchanged.
      if (fragment.textContent !== source) continue;
      code.replaceChildren(fragment);
      code.classList.add('hljs');
    }
  } catch {
    // The block stays readable as plain text.
  }
}

/* ── Tables ── */

const TABLE_WRAPPERS = '.tableWrapper, .table-wrapper, [data-table-wrapper]';
const tableFrames = new Map<HTMLElement, HTMLElement>();
let tableObserver: ResizeObserver | null = null;

/** Marks which edges still hide columns, and makes a scrolling table reachable by keyboard. */
function syncTable(scroller: HTMLElement, frame: HTMLElement): void {
  const max = scroller.scrollWidth - scroller.clientWidth;
  if (max <= 1) {
    delete frame.dataset.more;
    scroller.removeAttribute('tabindex');
    scroller.removeAttribute('role');
    scroller.removeAttribute('aria-label');
    return;
  }
  const offset = Math.abs(scroller.scrollLeft);
  frame.dataset.more = offset <= 1 ? 'end' : offset >= max - 1 ? 'start' : 'both';
  scroller.tabIndex = 0;
  scroller.setAttribute('role', 'region');
  scroller.setAttribute('aria-label', 'Table, scrolls sideways');
}

function frameTables(container: HTMLElement): void {
  for (const table of container.querySelectorAll<HTMLTableElement>('table')) {
    const parent = table.parentElement;
    if (!parent || parent.matches(TABLE_WRAPPERS) || parent.closest('table')) continue;
    let columns = 0;
    for (const cell of table.rows[0]?.cells ?? []) columns += cell.colSpan || 1;
    const frame = document.createElement('div');
    frame.setAttribute('data-table-frame', '');
    frame.dataset.cols = columns > 5 ? 'many' : String(columns);
    const scroller = document.createElement('div');
    scroller.setAttribute('data-table-wrapper', '');
    table.before(frame);
    scroller.append(table);
    frame.append(scroller);
    tableFrames.set(scroller, frame);
    scroller.addEventListener('scroll', () => syncTable(scroller, frame), { passive: true });
  }
  if (tableFrames.size === 0) return;
  if ('ResizeObserver' in window) {
    tableObserver ??= new ResizeObserver(() => {
      for (const [scroller, frame] of tableFrames) syncTable(scroller, frame);
    });
    for (const scroller of tableFrames.keys()) tableObserver.observe(scroller);
  }
  for (const [scroller, frame] of tableFrames) syncTable(scroller, frame);
}

async function copyCode(block: CodeBlock): Promise<void> {
  const text = (block.code ?? block.pre).textContent ?? '';
  try {
    await navigator.clipboard.writeText(text.replace(/\n$/u, ''));
  } catch {
    return;
  }
  block.copied = true;
  clearTimeout(copyTimers.get(block.key));
  copyTimers.set(
    block.key,
    setTimeout(() => {
      block.copied = false;
      copyTimers.delete(block.key);
    }, 1600),
  );
}

/* ── Mermaid ── */

let diagramObserver: IntersectionObserver | null = null;

async function drawDiagram(pre: HTMLElement): Promise<void> {
  if (pre.dataset.oxDiagram) return;
  pre.dataset.oxDiagram = 'pending';
  const source = (pre.querySelector(':scope > code') ?? pre).textContent ?? '';
  try {
    const svg = await renderMermaidSvg(source);
    if (!pre.isConnected) return;
    const output = document.createElement('div');
    output.className = 'ox-mermaid-output';
    output.setAttribute('role', 'img');
    output.setAttribute('aria-label', 'Diagram');
    output.append(svg);
    pre.before(output);
    pre.hidden = true;
    pre.dataset.oxDiagram = 'done';
  } catch {
    if (!pre.isConnected) return;
    pre.dataset.oxDiagram = 'failed';
    const note = document.createElement('p');
    note.className = 'ox-mermaid-error';
    note.textContent = 'This diagram could not be drawn. Its source is shown instead.';
    pre.after(note);
  }
}

function watchDiagrams(container: HTMLElement): void {
  diagramObserver?.disconnect();
  const diagrams = [...container.querySelectorAll<HTMLElement>('pre')].filter(isMermaid);
  if (diagrams.length === 0) return;
  if (!('IntersectionObserver' in window)) {
    for (const pre of diagrams) void drawDiagram(pre);
    return;
  }
  diagramObserver = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        diagramObserver?.unobserve(entry.target);
        void drawDiagram(entry.target as HTMLElement);
      }
    },
    { rootMargin: '300px 0px' },
  );
  for (const pre of diagrams) diagramObserver.observe(pre);
}

/* ── Link previews ── */

type PreviewState = { status: 'loading' } | { status: 'ready'; data: HoverPreview } | { status: 'failed' };

const OPEN_DELAY = 320;
const CLOSE_DELAY = 140;
const KINDS = new Set(['page', 'chapter', 'book', 'shelf', 'bookshelf']);

const card = ref<HTMLElement | null>(null);
const preview = shallowRef<PreviewState | null>(null);
const cardStyle = ref<{ left: string; top: string }>({ left: '0px', top: '-9999px' });
const cardPlaced = ref(false);
const cardId = 'ox-link-preview';
const previewCache = new Map<string, HoverPreview>();

let anchor: HTMLAnchorElement | null = null;
let openTimer: ReturnType<typeof setTimeout> | undefined;
let closeTimer: ReturnType<typeof setTimeout> | undefined;
let previewRequest: AbortController | null = null;
let pointerX = 0;
let lastPointerDownAt = 0;

function previewTarget(event: Event): HTMLAnchorElement | null {
  const element = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>('a[data-ox-preview-id]') : null;
  if (!element || !root.value?.contains(element)) return null;
  const kind = element.dataset.oxPreviewKind ?? 'page';
  return KINDS.has(kind) && /^\d{1,20}$/u.test(element.dataset.oxPreviewId ?? '') ? element : null;
}

function placeCard(): void {
  const element = card.value;
  if (!element || !anchor) return;
  // A link that wraps has one box per line: use the one under the pointer.
  const boxes = [...anchor.getClientRects()];
  const rect = boxes.find((box) => pointerX >= box.left && pointerX <= box.right) ?? boxes[0] ?? anchor.getBoundingClientRect();
  const margin = 8;
  const gap = 8;
  const width = element.offsetWidth;
  const height = element.offsetHeight;
  const below = rect.bottom + gap + height <= window.innerHeight - margin;
  const above = rect.top - gap - height >= 60;
  const top = below || !above ? rect.bottom + gap : rect.top - gap - height;
  const left = Math.min(
    Math.max(rect.left, margin),
    Math.max(margin, document.documentElement.clientWidth - margin - width),
  );
  cardStyle.value = { left: `${Math.round(left)}px`, top: `${Math.round(Math.max(margin, top))}px` };
  cardPlaced.value = true;
}

async function openPreview(element: HTMLAnchorElement): Promise<void> {
  const kind = element.dataset.oxPreviewKind ?? 'page';
  const id = element.dataset.oxPreviewId ?? '';
  const key = `${kind}/${id}`;
  releaseAnchor();
  anchor = element;
  // The native tooltip would sit on top of the card.
  const title = element.getAttribute('title');
  if (title !== null) {
    element.dataset.oxTitle = title;
    element.removeAttribute('title');
  }
  element.setAttribute('aria-describedby', cardId);
  cardPlaced.value = false;

  const cached = previewCache.get(key);
  preview.value = cached ? { status: 'ready', data: cached } : { status: 'loading' };
  void nextTick(placeCard);
  if (cached) return;

  previewRequest?.abort();
  const controller = new AbortController();
  previewRequest = controller;
  try {
    const data = await apiJson<HoverPreview>(`/ajax/hover-preview/${kind}/${id}`, { signal: controller.signal });
    if (controller.signal.aborted) return;
    if (!data || typeof data.title !== 'string') throw new Error('Invalid preview.');
    previewCache.set(key, data);
    if (anchor === element) preview.value = { status: 'ready', data };
  } catch {
    if (controller.signal.aborted) return;
    if (anchor === element) preview.value = { status: 'failed' };
  }
  void nextTick(placeCard);
}

function releaseAnchor(): void {
  if (!anchor) return;
  if (anchor.dataset.oxTitle !== undefined) {
    anchor.setAttribute('title', anchor.dataset.oxTitle);
    delete anchor.dataset.oxTitle;
  }
  anchor.removeAttribute('aria-describedby');
  anchor = null;
}

function closePreview(): void {
  clearTimeout(openTimer);
  clearTimeout(closeTimer);
  previewRequest?.abort();
  releaseAnchor();
  preview.value = null;
  cardPlaced.value = false;
}

function scheduleClose(): void {
  clearTimeout(openTimer);
  clearTimeout(closeTimer);
  closeTimer = setTimeout(closePreview, CLOSE_DELAY);
}

function onPointerDown(): void {
  lastPointerDownAt = performance.now();
}

function onPointerOver(event: PointerEvent): void {
  if (event.pointerType === 'touch') return;
  const element = previewTarget(event);
  if (!element) return;
  pointerX = event.clientX;
  clearTimeout(closeTimer);
  if (element === anchor) return;
  clearTimeout(openTimer);
  openTimer = setTimeout(() => void openPreview(element), preview.value ? 80 : OPEN_DELAY);
}

function onPointerOut(event: PointerEvent): void {
  if (event.pointerType === 'touch') return;
  if (!previewTarget(event)) return;
  const next = event.relatedTarget;
  if (next instanceof Node && card.value?.contains(next)) return;
  scheduleClose();
}

function onFocusIn(event: FocusEvent): void {
  if (performance.now() - lastPointerDownAt < 400) return;
  const element = previewTarget(event);
  if (!element) return;
  pointerX = element.getBoundingClientRect().left;
  clearTimeout(closeTimer);
  clearTimeout(openTimer);
  openTimer = setTimeout(() => void openPreview(element), OPEN_DELAY);
}

function onFocusOut(event: FocusEvent): void {
  if (previewTarget(event)) scheduleClose();
}

/** Links between pages stay inside the app. */
function onClick(event: MouseEvent): void {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
    return;
  }
  const element = previewTarget(event);
  if (!element || (element.target && element.target !== '_self') || element.hasAttribute('download')) return;
  let url: URL;
  try {
    url = new URL(element.href, window.location.href);
  } catch {
    return;
  }
  if (url.origin !== window.location.origin) return;
  event.preventDefault();
  closePreview();
  router.visit(url.href, {
    onSuccess: async () => {
      if (!url.hash) return;
      await nextTick();
      scrollToFragment(url.hash);
    },
  });
}

useEventListener(window, 'scroll', () => preview.value && closePreview(), { passive: true, capture: true });
useEventListener(window, 'resize', () => preview.value && closePreview(), { passive: true });
useEventListener(window, 'keydown', (event: KeyboardEvent) => {
  if (event.key === 'Escape' && preview.value) closePreview();
});

/* ── Lifecycle ── */

function enhance(): void {
  const container = root.value;
  if (!container) return;
  frameCode(container);
  frameTables(container);
  watchDiagrams(container);
  void highlightCode(codeBlocks.value);
}

function reset(): void {
  closePreview();
  diagramObserver?.disconnect();
  tableObserver?.disconnect();
  tableFrames.clear();
  highlightRun += 1;
  for (const timer of copyTimers.values()) clearTimeout(timer);
  copyTimers.clear();
  codeBlocks.value = [];
}

function scrollToFragment(hash: string): void {
  if (!hash) return;
  let id: string;
  try {
    id = decodeURIComponent(hash.slice(1));
  } catch {
    return;
  }
  const target = document.getElementById(id);
  if (!target?.closest('[data-ox-page-content]')) return;
  if (window.location.hash !== hash) {
    const current = new URL(window.location.href);
    current.hash = hash;
    window.history.replaceState(window.history.state, '', current);
  }
  target.scrollIntoView();
}

onMounted(() => {
  enhance();
  scrollToFragment(window.location.hash);
});
watch(() => props.html, reset, { flush: 'pre' });
watch(() => props.html, enhance, { flush: 'post' });
onBeforeUnmount(() => {
  reset();
  diagramObserver = null;
  tableObserver = null;
});

function holdPreview(): void {
  clearTimeout(closeTimer);
}

defineOptions({ inheritAttrs: false });
</script>

<template>
  <!-- eslint-disable vue/no-v-html -- `html` is sanitized by the server's HTML purifier. -->
  <div
    ref="root"
    v-bind="$attrs"
    :class="cn('ox-prose', props.wide && 'max-w-none')"
    data-ox-page-content
    @pointerdown="onPointerDown"
    @pointerover="onPointerOver"
    @pointerout="onPointerOut"
    @focusin="onFocusIn"
    @focusout="onFocusOut"
    @click="onClick"
    v-html="props.html"
  />

  <Teleport v-for="block in codeBlocks" :key="block.key" :to="block.mount">
    <!-- Named language: a header bar with the language and a copy button. -->
    <template v-if="block.language">
      <span
        class="inline-flex h-[1.375rem] items-center rounded-md border bg-card px-1.5 text-[0.6875rem] leading-none font-medium tracking-wide text-muted-foreground"
      >
        {{ block.label }}
      </span>
      <button
        type="button"
        class="inline-flex h-6 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground outline-none transition-colors hover:bg-card hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
        :aria-label="block.copied ? 'Copied' : `Copy ${block.label} code`"
        @click="copyCode(block)"
      >
        <component :is="block.copied ? Check : Copy" class="size-3.5" :class="block.copied && 'text-success'" aria-hidden="true" />
        {{ block.copied ? 'Copied' : 'Copy' }}
      </button>
    </template>
    <!-- Plain block: a copy button that floats in on hover or focus. -->
    <div v-else class="pointer-events-none absolute top-1.5 right-1.5" data-ox-code-tools>
      <button
        type="button"
        class="pointer-events-auto inline-flex h-7 items-center gap-1.5 rounded-md border bg-card/90 px-2 text-xs font-medium text-muted-foreground opacity-0 shadow-xs backdrop-blur-sm outline-none transition-[opacity,color] hover:text-foreground focus-visible:opacity-100 focus-visible:ring-[3px] focus-visible:ring-ring/40 group-hover/code:opacity-100 [@media(hover:none)]:opacity-100"
        :aria-label="block.copied ? 'Copied' : 'Copy code'"
        @click="copyCode(block)"
      >
        <component :is="block.copied ? Check : Copy" class="size-3.5" :class="block.copied && 'text-success'" aria-hidden="true" />
        {{ block.copied ? 'Copied' : 'Copy' }}
      </button>
    </div>
  </Teleport>

  <Teleport to="body">
    <div
      v-if="preview"
      :id="cardId"
      ref="card"
      role="tooltip"
      :style="cardStyle"
      :class="
        cn(
          'fixed z-40 w-80 max-w-[calc(100vw-1rem)] rounded-xl bg-popover p-3.5 text-popover-foreground shadow-overlay transition-opacity duration-100',
          cardPlaced ? 'opacity-100' : 'opacity-0',
        )
      "
      @mouseenter="holdPreview"
      @mouseleave="scheduleClose"
    >
      <div v-if="preview.status === 'loading'" class="flex flex-col gap-2" aria-label="Loading preview">
        <Skeleton class="h-3 w-24" />
        <Skeleton class="h-4 w-48" />
        <Skeleton class="h-3 w-full" />
        <Skeleton class="h-3 w-4/5" />
      </div>
      <p v-else-if="preview.status === 'failed'" class="text-[0.8125rem] text-muted-foreground">
        No preview available for this link.
      </p>
      <div v-else class="flex flex-col gap-1.5">
        <p
          v-if="preview.data.breadcrumbs?.length"
          class="truncate text-xs text-muted-foreground"
        >
          {{ preview.data.breadcrumbs.map((crumb) => crumb.label).join(' / ') }}
        </p>
        <p class="text-sm leading-snug font-semibold text-foreground">{{ preview.data.title }}</p>
        <p v-if="preview.data.excerpt" class="line-clamp-4 text-[0.8125rem] leading-relaxed text-muted-foreground">
          {{ preview.data.excerpt }}
        </p>
        <div
          v-if="statusTone(preview.data.status) || preview.data.updated_relative"
          class="mt-1 flex items-center gap-2 text-xs text-muted-foreground"
        >
          <span
            v-if="statusTone(preview.data.status)"
            :class="cn('inline-flex items-center gap-1.5 font-medium', statusTone(preview.data.status)?.text)"
          >
            <span :class="cn('size-1.5 rounded-full', statusTone(preview.data.status)?.dot)" aria-hidden="true" />
            {{ STATUS_LABELS[preview.data.status ?? ''] }}
          </span>
          <span v-if="preview.data.updated_relative">Updated {{ preview.data.updated_relative }}</span>
        </div>
      </div>
    </div>
  </Teleport>
</template>
