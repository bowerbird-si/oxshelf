<script setup lang="ts">
import { computed, nextTick, ref, watch, type Component } from 'vue';
import { router } from '@inertiajs/vue3';
import { useDebounceFn } from '@vueuse/core';
import {
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
} from 'reka-ui';
import {
  BookPlus,
  BookText,
  CornerDownLeft,
  FileText,
  FolderClosed,
  Hash,
  LibraryBig,
  LoaderCircle,
  Plug,
  Search,
  Settings,
  Sparkles,
  SquareTerminal,
  SunMoon,
  Waypoints,
} from 'lucide-vue-next';
import { Badge, Kbd } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useTheme } from '@/composables/useTheme';
import { apiJson, cn, mountUrl } from '@/lib/utils';

interface PaletteResult {
  id: number;
  kind: string;
  name: string;
  url: string;
  book?: string | null;
  preview?: string | null;
  match_kind?: string | null;
}

interface PaletteTag {
  name: string;
  count: number;
  url: string;
}

interface PaletteResponse {
  query: string;
  results: PaletteResult[];
  recent: PaletteResult[];
  tags: PaletteTag[];
}

interface Entry {
  id: string;
  group: string;
  label: string;
  /** Secondary line: the containing book, a preview, a usage count. */
  detail?: string;
  icon: Component;
  tone?: string;
  /** `keyword` / `semantic` marker on search results. */
  match?: string | null;
  /** Highlight the typed query inside the label. */
  highlight?: boolean;
  run: () => void;
}

const open = defineModel<boolean>('open', { default: false });

const { app, user, can } = useAuth();
const { isDark, toggleTheme } = useTheme();

const query = ref('');
const loading = ref(false);
const failed = ref(false);
const data = ref<PaletteResponse | null>(null);
/** The idle payload (recent pages, tags) is reused between openings. */
let idleCache: PaletteResponse | null = null;
let controller: AbortController | null = null;

const activeIndex = ref(0);
const listEl = ref<HTMLElement | null>(null);
const inputEl = ref<HTMLInputElement | null>(null);

const term = computed(() => query.value.trim());

const KINDS: Record<string, { icon: Component; tone: string; label: string }> = {
  shelf: { icon: LibraryBig, tone: 'text-shelf', label: 'Shelf' },
  bookshelf: { icon: LibraryBig, tone: 'text-shelf', label: 'Shelf' },
  book: { icon: BookText, tone: 'text-book', label: 'Book' },
  chapter: { icon: FolderClosed, tone: 'text-chapter', label: 'Chapter' },
  page: { icon: FileText, tone: 'text-page', label: 'Page' },
};

/** Server previews may carry highlight markup; reduce them to plain text. */
function plainText(value: string | null | undefined): string {
  if (!value) return '';
  const text = value.includes('<')
    ? (new DOMParser().parseFromString(value, 'text/html').body.textContent ?? '')
    : value;
  const collapsed = text.replace(/\s+/g, ' ').trim();
  return collapsed.length > 150 ? `${collapsed.slice(0, 149)}…` : collapsed;
}

function close(): void {
  open.value = false;
}

function visit(url: string): void {
  close();
  router.visit(mountUrl(url));
}

/** Standalone documents (the API reference) need a full page load. */
function leave(url: string): void {
  close();
  window.location.assign(mountUrl(url));
}

function entityEntry(item: PaletteResult, group: string, highlight: boolean): Entry {
  const kind = KINDS[item.kind] ?? KINDS.page;
  const preview = plainText(item.preview);
  const detail = [item.book || (item.kind !== 'page' ? kind.label : ''), preview].filter(Boolean).join(' · ');
  return {
    id: `${group}-${item.kind}-${item.id}`,
    group,
    label: item.name,
    detail,
    icon: kind.icon,
    tone: kind.tone,
    match: item.match_kind ?? null,
    highlight,
    run: () => visit(item.url),
  };
}

const actions = computed<Entry[]>(() => {
  const group = term.value ? 'Actions' : 'Quick actions';
  const list: Entry[] = [];
  if (can('book-create-all')) {
    list.push({ id: 'a-new-book', group, label: 'New Book', icon: BookPlus, run: () => visit('/create-book') });
  }
  list.push(
    {
      id: 'a-theme',
      group,
      label: 'Toggle Theme',
      detail: isDark.value ? 'Switch to light' : 'Switch to dark',
      icon: SunMoon,
      run: () => {
        void toggleTheme();
        close();
      },
    },
    { id: 'a-library', group, label: 'Library', detail: 'All books and shelves', icon: LibraryBig, run: () => visit('/books') },
    { id: 'a-graph', group, label: 'Graph', detail: 'How pages link together', icon: Waypoints, run: () => visit('/graph') },
  );
  if (app.value?.mcpEnabled && user.value) {
    list.push({
      id: 'a-mcp',
      group,
      label: 'MCP Server',
      detail: 'Connect AI clients via OAuth 2.1',
      icon: Plug,
      run: () => visit('/my-account/auth#mcp-connections'),
    });
  }
  if (user.value?.can_settings) {
    list.push({ id: 'a-settings', group, label: 'Settings', icon: Settings, run: () => visit('/settings') });
  }
  list.push({ id: 'a-api', group, label: 'API Docs', icon: SquareTerminal, run: () => leave('/api/docs') });
  return list;
});

const entries = computed<Entry[]>(() => {
  const q = term.value;
  if (q) {
    const needle = q.toLowerCase();
    return [
      // Keep the previous matches on screen while the next request is in flight.
      ...(data.value && data.value.query !== '' ? data.value.results : []).map((item) =>
        entityEntry(item, 'Results', true),
      ),
      {
        id: 'search-all',
        group: 'Search',
        label: `Search everything for “${q}”`,
        icon: Search,
        run: () => visit(`/search?term=${encodeURIComponent(q)}`),
      },
      ...actions.value.filter(
        (action) =>
          action.label.toLowerCase().includes(needle) ||
          (action.detail?.toLowerCase().includes(needle) ?? false),
      ),
    ];
  }
  const idle = data.value?.query === '' ? data.value : idleCache;
  return [
    ...(idle?.recent ?? []).map((item) => entityEntry(item, 'Recent pages', false)),
    ...actions.value,
    ...(idle?.tags ?? []).map<Entry>((tag) => ({
      id: `tag-${tag.name}`,
      group: 'Tags',
      label: tag.name,
      detail: `${tag.count} ${tag.count === 1 ? 'use' : 'uses'}`,
      icon: Hash,
      run: () => visit(tag.url),
    })),
  ];
});

const groups = computed(() => {
  const out: Array<{ label: string; items: Array<{ entry: Entry; index: number }> }> = [];
  entries.value.forEach((entry, index) => {
    const last = out[out.length - 1];
    if (last && last.label === entry.group) last.items.push({ entry, index });
    else out.push({ label: entry.group, items: [{ entry, index }] });
  });
  return out;
});

const activeId = computed(() => {
  const entry = entries.value[activeIndex.value];
  return entry ? `palette-option-${entry.id}` : undefined;
});

const settled = computed(() => !loading.value && data.value?.query === term.value);
const noResults = computed(
  () => term.value !== '' && settled.value && !failed.value && (data.value?.results.length ?? 0) === 0,
);

/** Splits a label around the typed query so matches can be emphasised. */
function parts(label: string): Array<{ text: string; hit: boolean }> {
  const q = term.value;
  if (!q) return [{ text: label, hit: false }];
  const lower = label.toLowerCase();
  const needle = q.toLowerCase();
  const out: Array<{ text: string; hit: boolean }> = [];
  let from = 0;
  for (;;) {
    const at = lower.indexOf(needle, from);
    if (at === -1) break;
    if (at > from) out.push({ text: label.slice(from, at), hit: false });
    out.push({ text: label.slice(at, at + needle.length), hit: true });
    from = at + needle.length;
  }
  if (from < label.length) out.push({ text: label.slice(from), hit: false });
  return out.length ? out : [{ text: label, hit: false }];
}

async function fetchResults(q: string): Promise<void> {
  controller?.abort();
  const current = new AbortController();
  controller = current;
  loading.value = true;
  failed.value = false;
  try {
    const response = await apiJson<PaletteResponse>(`/ajax/ui/search?q=${encodeURIComponent(q)}`, {
      signal: current.signal,
    });
    if (current.signal.aborted) return;
    const payload: PaletteResponse = {
      query: q,
      results: Array.isArray(response?.results) ? response.results : [],
      recent: Array.isArray(response?.recent) ? response.recent : [],
      tags: Array.isArray(response?.tags) ? response.tags : [],
    };
    if (q === '') idleCache = payload;
    data.value = payload;
  } catch (error) {
    if (current.signal.aborted || (error instanceof DOMException && error.name === 'AbortError')) return;
    failed.value = true;
  } finally {
    if (controller === current) {
      controller = null;
      loading.value = false;
    }
  }
}

const fetchDebounced = useDebounceFn((q: string) => {
  // The field may have changed again while the timer ran.
  if (q === term.value && open.value) void fetchResults(q);
}, 170);

watch(term, (q) => {
  activeIndex.value = 0;
  if (!open.value) return;
  if (q === '') {
    controller?.abort();
    loading.value = false;
    void fetchResults('');
  } else {
    loading.value = true;
    void fetchDebounced(q);
  }
});

watch(open, (isOpen) => {
  if (isOpen) {
    query.value = '';
    activeIndex.value = 0;
    failed.value = false;
    data.value = idleCache;
    void fetchResults('');
  } else {
    controller?.abort();
    controller = null;
    loading.value = false;
  }
});

watch(
  () => entries.value.length,
  (length) => {
    if (activeIndex.value >= length) activeIndex.value = Math.max(0, length - 1);
  },
);

function move(delta: number): void {
  const length = entries.value.length;
  if (length === 0) return;
  activeIndex.value = (activeIndex.value + delta + length) % length;
  void nextTick(() => {
    listEl.value?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  });
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing) return;
  switch (event.key) {
    case 'ArrowDown':
      event.preventDefault();
      move(1);
      break;
    case 'ArrowUp':
      event.preventDefault();
      move(-1);
      break;
    case 'Enter':
      event.preventDefault();
      entries.value[activeIndex.value]?.run();
      break;
    default:
  }
}

function onOpenAutoFocus(event: Event): void {
  event.preventDefault();
  inputEl.value?.focus();
}

function matchLabel(match: string): string {
  return match.charAt(0).toUpperCase() + match.slice(1);
}
</script>

<template>
  <DialogRoot v-model:open="open">
    <DialogPortal>
      <DialogOverlay
        class="fixed inset-0 z-50 bg-scrim backdrop-blur-[2px] duration-150 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0"
      />
      <DialogContent
        data-slot="command-palette"
        class="fixed top-[max(1rem,11dvh)] left-1/2 z-50 flex max-h-[min(32rem,calc(100dvh-2rem))] w-[calc(100%-1.5rem)] max-w-[40rem] -translate-x-1/2 flex-col overflow-hidden rounded-xl bg-popover text-popover-foreground shadow-modal outline-none duration-150 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-[0.98] data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-[0.98] data-[state=open]:slide-in-from-top-2"
        @open-auto-focus="onOpenAutoFocus"
      >
        <DialogTitle class="sr-only">Search and commands</DialogTitle>
        <DialogDescription class="sr-only">
          Search pages, books and shelves, or run a quick action. Use the arrow keys to move and Enter to
          open.
        </DialogDescription>

        <!-- Field -->
        <div class="flex h-12 shrink-0 items-center gap-2.5 border-b px-4">
          <LoaderCircle
            v-if="loading"
            class="size-4 shrink-0 animate-spin text-muted-foreground"
            aria-hidden="true"
          />
          <Search v-else class="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          <input
            ref="inputEl"
            v-model="query"
            type="text"
            role="combobox"
            aria-autocomplete="list"
            aria-expanded="true"
            aria-controls="palette-listbox"
            :aria-activedescendant="activeId"
            aria-label="Search pages, books and commands"
            placeholder="Search pages, books and commands…"
            autocomplete="off"
            autocorrect="off"
            autocapitalize="off"
            spellcheck="false"
            enterkeyhint="go"
            class="h-full min-w-0 flex-1 bg-transparent text-[0.9375rem] text-foreground outline-none placeholder:text-muted-foreground/70"
            @keydown="onKeydown"
          />
          <Kbd class="hidden sm:inline-flex">Esc</Kbd>
        </div>

        <!-- Results -->
        <div
          id="palette-listbox"
          ref="listEl"
          role="listbox"
          aria-label="Results"
          class="min-h-0 flex-1 scroll-py-2 overflow-y-auto overscroll-contain p-2"
        >
          <p
            v-if="failed"
            role="status"
            class="mx-2 mt-1 mb-2 rounded-md border border-destructive/20 bg-destructive/8 px-3 py-2 text-[0.8125rem] text-destructive"
          >
            Search is unavailable right now. Try again in a moment.
          </p>
          <p v-else-if="noResults" role="status" class="px-3 pt-2 pb-1 text-[0.8125rem] text-muted-foreground">
            No pages, books or shelves match “{{ term }}”.
          </p>

          <div v-for="group in groups" :key="group.label" role="group" :aria-label="group.label" class="pb-1 last:pb-0">
            <div
              class="px-2 pt-2 pb-1 text-[0.6875rem] font-medium tracking-wide text-muted-foreground/90 uppercase"
              aria-hidden="true"
            >
              {{ group.label }}
            </div>
            <div
              v-for="{ entry, index } in group.items"
              :id="`palette-option-${entry.id}`"
              :key="entry.id"
              role="option"
              :aria-selected="index === activeIndex"
              :class="
                cn(
                  'group/option flex min-h-10 cursor-default items-center gap-3 rounded-md px-2 py-1.5 select-none',
                  index === activeIndex && 'bg-accent text-accent-foreground',
                )
              "
              @mousemove="activeIndex = index"
              @click="entry.run()"
            >
              <span
                :class="
                  cn(
                    'flex size-7 shrink-0 items-center justify-center rounded-md border bg-card',
                    entry.tone ?? 'text-muted-foreground',
                  )
                "
                aria-hidden="true"
              >
                <component :is="entry.icon" class="size-3.5" :stroke-width="1.9" />
              </span>
              <span class="flex min-w-0 flex-1 flex-col">
                <span class="truncate text-[0.8125rem] leading-5 text-foreground">
                  <template v-if="entry.highlight">
                    <template v-for="(part, i) in parts(entry.label)" :key="i">
                      <mark v-if="part.hit" class="bg-transparent font-semibold text-foreground underline decoration-primary/60 decoration-2 underline-offset-[3px]">{{ part.text }}</mark>
                      <template v-else>{{ part.text }}</template>
                    </template>
                  </template>
                  <template v-else>{{ entry.label }}</template>
                </span>
                <span v-if="entry.detail" class="truncate text-xs leading-4 text-muted-foreground">
                  {{ entry.detail }}
                </span>
              </span>
              <Badge v-if="entry.match === 'semantic'" variant="info" size="sm" class="shrink-0">
                <Sparkles aria-hidden="true" />
                Semantic
              </Badge>
              <Badge v-else-if="entry.match" variant="outline" size="sm" class="shrink-0">
                {{ matchLabel(entry.match) }}
              </Badge>
              <CornerDownLeft
                :class="
                  cn(
                    'size-3.5 shrink-0 text-muted-foreground',
                    index === activeIndex ? 'opacity-100' : 'opacity-0',
                  )
                "
                aria-hidden="true"
              />
            </div>
          </div>

          <div v-if="groups.length === 0 && loading" class="flex flex-col gap-1 p-1" aria-hidden="true">
            <div v-for="n in 4" :key="n" class="flex h-10 items-center gap-3 px-1">
              <span class="shimmer size-7 rounded-md bg-muted" />
              <span class="shimmer h-3 flex-1 rounded-sm bg-muted" />
            </div>
          </div>
        </div>

        <!-- Hints -->
        <div
          class="flex h-9 shrink-0 items-center justify-between gap-3 border-t bg-muted/40 px-3 text-xs text-muted-foreground"
          aria-hidden="true"
        >
          <div class="flex items-center gap-3">
            <span class="flex items-center gap-1"><Kbd>↑</Kbd><Kbd>↓</Kbd> Navigate</span>
            <span class="flex items-center gap-1"><Kbd>↵</Kbd> Open</span>
          </div>
          <span v-if="app?.embeddingsEnabled" class="hidden items-center gap-1 sm:flex">
            <Sparkles class="size-3 text-info" />
            Semantic search on
          </span>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
