import { reactive, type ComputedRef, type InjectionKey } from 'vue';
import { router } from '@inertiajs/vue3';
import { apiJson } from '@/lib/utils';
import type { NavTreeNode } from '@/types/inertia';

/**
 * Sidebar tree state. It lives at module level so it survives Inertia visits
 * (layouts remount per page) and is shared by the desktop sidebar and the
 * mobile drawer: expansion, the per-book node cache, the roving tab stop and
 * the scroll offset all carry over.
 */

export type TreeKind = 'shelf' | 'book' | 'chapter' | 'page';

export interface TreeItem {
  /** Path-qualified key, unique even when a book sits on several shelves. */
  key: string;
  kind: TreeKind;
  id: number;
  name: string;
  url: string;
  hue?: number;
  draft?: boolean;
  children: TreeItem[];
}

export type BookStatus = 'loading' | 'ready' | 'error';

interface BookEntry {
  status: BookStatus;
  items: NavTreeNode[];
}

interface NavBookResponse {
  book_id: number;
  items: NavTreeNode[];
}

const STORAGE_KEY = 'oxshelf:nav-expanded';

function readExpanded(): Record<string, boolean> {
  try {
    const raw = window.sessionStorage.getItem(STORAGE_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      const out: Record<string, boolean> = {};
      for (const [key, value] of Object.entries(parsed)) if (value === true) out[key] = true;
      return out;
    }
  } catch {
    // Storage can be unavailable (private windows, blocked site data).
  }
  return {};
}

function writeExpanded(): void {
  try {
    window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(navTreeState.expanded));
  } catch {
    // Per-viewer convenience only.
  }
}

const restored = typeof window === 'undefined' ? {} : readExpanded();

export const navTreeState = reactive({
  expanded: restored as Record<string, boolean>,
  books: {} as Record<number, BookEntry>,
  /** Key of the row that currently owns the tree's single tab stop. */
  focusKey: null as string | null,
  /** Scroll offset of the sidebar's tree region, restored after navigation. */
  scrollTop: 0,
  /** False until the first layout mount has applied its default expansion. */
  initialised: Object.keys(restored).length > 0,
});

export function isExpanded(key: string): boolean {
  return navTreeState.expanded[key] === true;
}

export function setExpanded(key: string, open: boolean): void {
  if (open) navTreeState.expanded[key] = true;
  else delete navTreeState.expanded[key];
  writeExpanded();
}

const inflight = new Map<number, Promise<void>>();

/** Loads a book's chapters and pages once; `force` refreshes a cached book. */
export function loadBook(bookId: number, force = false): Promise<void> {
  const existing = navTreeState.books[bookId];
  if (existing?.status === 'ready' && !force) return Promise.resolve();
  const pending = inflight.get(bookId);
  if (pending) return pending;

  // Keep stale rows on screen while a refresh is in flight.
  if (!existing || existing.status === 'error') {
    navTreeState.books[bookId] = { status: 'loading', items: existing?.items ?? [] };
  }

  const request = apiJson<NavBookResponse>(`/ajax/ui/nav/book/${bookId}`)
    .then((data) => {
      navTreeState.books[bookId] = {
        status: 'ready',
        items: Array.isArray(data?.items) ? data.items : [],
      };
    })
    .catch(() => {
      const current = navTreeState.books[bookId];
      navTreeState.books[bookId] = { status: 'error', items: current?.items ?? [] };
    })
    .finally(() => {
      inflight.delete(bookId);
    });
  inflight.set(bookId, request);
  return request;
}

export function bookStatus(bookId: number): BookStatus | null {
  return navTreeState.books[bookId]?.status ?? null;
}

/** Refreshes every cached book (after content was created, moved or renamed). */
export function refreshNavBooks(): void {
  for (const id of Object.keys(navTreeState.books)) void loadBook(Number(id), true);
}

/** Drops one book from the cache, or the whole cache. */
export function invalidateNavBook(bookId?: number): void {
  if (bookId === undefined) {
    for (const id of Object.keys(navTreeState.books)) delete navTreeState.books[Number(id)];
  } else {
    delete navTreeState.books[bookId];
  }
}

export function toTreeItems(nodes: NavTreeNode[], parentKey: string): TreeItem[] {
  return nodes.map((node) => {
    const key = `${parentKey}/${node.kind === 'chapter' ? 'c' : 'p'}${node.id}`;
    return {
      key,
      kind: node.kind,
      id: node.id,
      name: node.name,
      url: node.url,
      draft: node.draft === true,
      children: toTreeItems(node.children ?? [], key),
    };
  });
}

/** Keys of the ancestors of a chapter or page inside a loaded book. */
export function pathToNode(
  nodes: NavTreeNode[],
  parentKey: string,
  match: (node: NavTreeNode) => boolean,
): string[] | null {
  for (const node of nodes) {
    const key = `${parentKey}/${node.kind === 'chapter' ? 'c' : 'p'}${node.id}`;
    if (match(node)) return [];
    const below = pathToNode(node.children ?? [], key, match);
    if (below) return [key, ...below];
  }
  return null;
}

export interface NavTreeContext {
  /** The most specific active entity: the row that gets the highlight pill. */
  isActive: (item: TreeItem) => boolean;
  /** An ancestor of the active entity: emphasised, not highlighted. */
  isOnPath: (item: TreeItem) => boolean;
  activePageId: ComputedRef<number | null>;
  /** Called when a row is followed, so a mobile drawer can close. */
  navigate: () => void;
}

export const NAV_TREE: InjectionKey<NavTreeContext> = Symbol('oxshelf-nav-tree');

// Content changes arrive as non-GET Inertia visits; refresh cached books so
// new, renamed and moved pages show up without a full reload.
let listening = false;
export function watchContentChanges(): void {
  if (listening || typeof window === 'undefined') return;
  listening = true;
  router.on('finish', (event) => {
    const visit = event.detail.visit;
    if (visit.method !== 'get' && visit.completed) refreshNavBooks();
  });
}
