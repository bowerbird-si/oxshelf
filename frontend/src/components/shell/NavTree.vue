<script setup lang="ts">
import { computed, nextTick, onMounted, provide, ref, watch } from 'vue';
import { usePage } from '@inertiajs/vue3';
import type { NavData, NavTreeNode, SharedProps } from '@/types/inertia';
import NavTreeItem from './NavTreeItem.vue';
import {
  NAV_TREE,
  loadBook,
  navTreeState,
  pathToNode,
  setExpanded,
  watchContentChanges,
  type TreeItem,
} from './navTree';

const props = defineProps<{
  activeShelfId?: number | null;
  activeBookId?: number | null;
  activeChapterId?: number | null;
  activePageId?: number | null;
}>();

const emit = defineEmits<{ navigate: [] }>();

const page = usePage<SharedProps>();
const root = ref<HTMLElement | null>(null);

const nav = computed<NavData>(() => page.props.nav ?? { shelves: [], books: [] });
const shelfId = computed(() => props.activeShelfId ?? null);
const bookId = computed(() => props.activeBookId ?? null);
const chapterId = computed(() => props.activeChapterId ?? null);
const pageId = computed(() => props.activePageId ?? null);

function bookItem(book: NavData['books'][number], parentKey: string | null): TreeItem {
  return {
    key: parentKey ? `${parentKey}/b${book.id}` : `b${book.id}`,
    kind: 'book',
    id: book.id,
    name: book.name,
    url: book.url,
    hue: book.hue,
    children: [],
  };
}

const shelves = computed<TreeItem[]>(() => {
  const byId = new Map(nav.value.books.map((book) => [book.id, book]));
  return nav.value.shelves.map((shelf) => {
    const key = `s${shelf.id}`;
    return {
      key,
      kind: 'shelf' as const,
      id: shelf.id,
      name: shelf.name,
      url: shelf.url,
      hue: shelf.hue,
      children: shelf.book_ids
        .map((id) => byId.get(id))
        .filter((book): book is NavData['books'][number] => book !== undefined)
        .map((book) => bookItem(book, key)),
    };
  });
});

/** Books that sit on no visible shelf. */
const looseBooks = computed<TreeItem[]>(() => {
  const shelved = new Set(nav.value.shelves.flatMap((shelf) => shelf.book_ids));
  return nav.value.books.filter((book) => !shelved.has(book.id)).map((book) => bookItem(book, null));
});

const isEmpty = computed(() => shelves.value.length === 0 && looseBooks.value.length === 0);

function containsPage(nodes: TreeItem[], id: number): boolean {
  return nodes.some((node) => (node.kind === 'page' && node.id === id) || containsPage(node.children, id));
}

provide(NAV_TREE, {
  activePageId: pageId,
  isActive(item) {
    if (pageId.value !== null) return item.kind === 'page' && item.id === pageId.value;
    if (chapterId.value !== null) return item.kind === 'chapter' && item.id === chapterId.value;
    if (bookId.value !== null) return item.kind === 'book' && item.id === bookId.value;
    return item.kind === 'shelf' && item.id === shelfId.value;
  },
  isOnPath(item) {
    switch (item.kind) {
      case 'shelf':
        return item.id === shelfId.value;
      case 'book':
        return item.id === bookId.value;
      case 'chapter':
        return item.id === chapterId.value || (pageId.value !== null && containsPage(item.children, pageId.value));
      default:
        return pageId.value !== null && containsPage(item.children, pageId.value);
    }
  },
  navigate: () => emit('navigate'),
});

/** Opens the branch that leads to the active entity and loads its book. */
function revealActive(): void {
  const activeBook = bookId.value;
  const shelf =
    nav.value.shelves.find((s) => s.id === shelfId.value) ??
    (activeBook !== null ? nav.value.shelves.find((s) => s.book_ids.includes(activeBook)) : undefined);

  if (shelf) setExpanded(`s${shelf.id}`, true);

  if (activeBook === null) {
    // First visit with nothing selected: a small library reads better open.
    if (!navTreeState.initialised && !shelf && nav.value.shelves.length <= 4) {
      for (const s of nav.value.shelves) setExpanded(`s${s.id}`, true);
    }
    navTreeState.initialised = true;
    return;
  }
  navTreeState.initialised = true;

  const bookKey = shelf ? `s${shelf.id}/b${activeBook}` : `b${activeBook}`;
  const wanted = { chapter: chapterId.value, page: pageId.value };
  if (wanted.chapter === null && wanted.page === null) {
    // On a book page itself the outline is the point: show it.
    setExpanded(bookKey, true);
    void loadBook(activeBook);
    return;
  }

  setExpanded(bookKey, true);
  void loadBook(activeBook).then(() => {
    const items: NavTreeNode[] = navTreeState.books[activeBook]?.items ?? [];
    const match = (node: NavTreeNode): boolean =>
      wanted.page !== null
        ? node.kind === 'page' && node.id === wanted.page
        : node.kind === 'chapter' && node.id === wanted.chapter;
    for (const key of pathToNode(items, bookKey, match) ?? []) setExpanded(key, true);
    // A chapter that is itself the active entity opens to show its pages.
    if (wanted.page === null && wanted.chapter !== null) {
      const chapterKey = `${bookKey}/c${wanted.chapter}`;
      setExpanded(chapterKey, true);
    }
    void nextTick(scrollActiveIntoView);
  });
}

function rows(): HTMLElement[] {
  return Array.from(root.value?.querySelectorAll<HTMLElement>('[data-tree-row]') ?? []);
}

/** Keeps exactly one row in the tab order (roving tabindex). */
function ensureTabStop(): void {
  const all = rows();
  if (all.length === 0) return;
  const current = all.find((row) => row.getAttribute('aria-current') === 'page');
  // Until the reader moves into the tree, Tab should land on the current page.
  if (current && !root.value?.contains(document.activeElement)) {
    navTreeState.focusKey = current.dataset.key ?? null;
    return;
  }
  if (all.some((row) => row.dataset.key === navTreeState.focusKey)) return;
  navTreeState.focusKey = (current ?? all[0]).dataset.key ?? null;
}

function scrollActiveIntoView(): void {
  const current = root.value?.querySelector<HTMLElement>('[aria-current="page"]');
  current?.scrollIntoView({ block: 'nearest' });
}

function onKeydown(event: KeyboardEvent): void {
  if (event.altKey || event.ctrlKey || event.metaKey) return;
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  const all = rows();
  if (all.length === 0) return;
  const index = all.indexOf(document.activeElement as HTMLElement);
  if (index === -1) return;
  event.preventDefault();
  const next =
    event.key === 'Home'
      ? 0
      : event.key === 'End'
        ? all.length - 1
        : event.key === 'ArrowDown'
          ? Math.min(index + 1, all.length - 1)
          : Math.max(index - 1, 0);
  all[next]?.focus();
}

watch([shelfId, bookId, chapterId, pageId, () => nav.value.shelves.length], revealActive, {
  immediate: true,
});

watch(
  [() => navTreeState.expanded, () => navTreeState.books, shelves, looseBooks],
  () => void nextTick(ensureTabStop),
  { deep: true, flush: 'post' },
);

onMounted(() => {
  watchContentChanges();
  ensureTabStop();
});
</script>

<template>
  <div ref="root" @keydown="onKeydown">
    <p v-if="isEmpty" class="px-2 py-1.5 text-xs leading-relaxed text-muted-foreground">
      Nothing here yet. Books and shelves you can see will appear in this list.
    </p>

    <ul v-if="shelves.length" role="tree" aria-label="Shelves" class="flex flex-col gap-px">
      <NavTreeItem v-for="shelf in shelves" :key="shelf.key" :item="shelf" :level="1" />
    </ul>

    <template v-if="looseBooks.length">
      <p
        v-if="shelves.length"
        class="mt-4 mb-1 px-2 text-[0.6875rem] font-medium tracking-wide text-muted-foreground/90 uppercase"
      >
        Books
      </p>
      <ul role="tree" aria-label="Books" class="flex flex-col gap-px">
        <NavTreeItem v-for="book in looseBooks" :key="book.key" :item="book" :level="1" />
      </ul>
    </template>
  </div>
</template>
