<script setup lang="ts">
import { computed, inject } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  BookText,
  ChevronRight,
  FileText,
  FolderClosed,
  FolderOpen,
  LibraryBig,
  LoaderCircle,
  RotateCw,
} from 'lucide-vue-next';
import { cn, mountUrl } from '@/lib/utils';
import {
  NAV_TREE,
  bookStatus,
  isExpanded,
  loadBook,
  navTreeState,
  setExpanded,
  toTreeItems,
  type TreeItem,
} from './navTree';

const props = defineProps<{
  item: TreeItem;
  level: number;
}>();

const tree = inject(NAV_TREE);

const isBook = computed(() => props.item.kind === 'book');
const status = computed(() => (isBook.value ? bookStatus(props.item.id) : null));
const open = computed(() => isExpanded(props.item.key));

const children = computed<TreeItem[]>(() =>
  isBook.value
    ? toTreeItems(navTreeState.books[props.item.id]?.items ?? [], props.item.key)
    : props.item.children,
);

/** Books always disclose (their contents load on demand). */
const expandable = computed(() => isBook.value || children.value.length > 0);
const active = computed(() => tree?.isActive(props.item) ?? false);
const onPath = computed(() => !active.value && (tree?.isOnPath(props.item) ?? false));
const groupId = computed(() => `nav-group-${props.item.key.replace(/[^a-z0-9]/gi, '-')}`);

const icon = computed(() => {
  switch (props.item.kind) {
    case 'shelf':
      return LibraryBig;
    case 'book':
      return BookText;
    case 'chapter':
      return open.value ? FolderOpen : FolderClosed;
    default:
      return FileText;
  }
});

const iconTone = computed(() => {
  switch (props.item.kind) {
    case 'shelf':
      return 'text-shelf';
    case 'book':
      return 'text-book';
    case 'chapter':
      return 'text-chapter';
    default:
      return active.value ? 'text-page' : 'text-muted-foreground/80';
  }
});

function expand(): void {
  setExpanded(props.item.key, true);
  if (isBook.value) void loadBook(props.item.id);
}

function toggle(): void {
  if (open.value) setExpanded(props.item.key, false);
  else expand();
}

function retry(): void {
  void loadBook(props.item.id, true);
}

function focusRow(el: Element | null | undefined): void {
  if (el instanceof HTMLElement) el.focus();
}

function onKeydown(event: KeyboardEvent): void {
  if (event.altKey || event.ctrlKey || event.metaKey) return;
  const row = event.currentTarget as HTMLElement;
  const li = row.closest('li');
  switch (event.key) {
    case 'ArrowRight':
      event.preventDefault();
      if (!expandable.value) return;
      if (!open.value) expand();
      else focusRow(li?.querySelector(':scope > ul [data-tree-row]'));
      break;
    case 'ArrowLeft':
      event.preventDefault();
      if (expandable.value && open.value) setExpanded(props.item.key, false);
      else focusRow(li?.parentElement?.closest('li')?.querySelector(':scope > div [data-tree-row]'));
      break;
    case ' ':
      if (expandable.value) {
        event.preventDefault();
        toggle();
      }
      break;
    default:
  }
}
</script>

<template>
  <li role="none">
    <div
      :class="
        cn(
          'group/row relative flex h-[1.875rem] items-center rounded-md pr-1.5 text-[0.8125rem] transition-colors',
          'has-[[data-tree-row]:focus-visible]:ring-2 has-[[data-tree-row]:focus-visible]:ring-sidebar-ring/60',
          active
            ? 'bg-sidebar-accent font-medium text-sidebar-accent-foreground'
            : 'hover:bg-sidebar-accent/70 hover:text-sidebar-accent-foreground',
          onPath ? 'text-sidebar-accent-foreground' : !active && 'text-sidebar-foreground',
        )
      "
    >
      <button
        v-if="expandable"
        type="button"
        tabindex="-1"
        aria-hidden="true"
        class="flex h-full w-6 shrink-0 items-center justify-center rounded-md text-muted-foreground/70 outline-none hover:text-foreground"
        @click="toggle"
      >
        <LoaderCircle v-if="status === 'loading'" class="size-3 animate-spin" />
        <ChevronRight
          v-else
          :class="cn('size-3.5 transition-transform duration-150 ease-out', open && 'rotate-90')"
          :stroke-width="2.25"
        />
      </button>
      <span v-else class="w-6 shrink-0" aria-hidden="true" />

      <Link
        :href="mountUrl(item.url)"
        role="treeitem"
        data-tree-row
        :data-key="item.key"
        :aria-level="level"
        :aria-expanded="expandable ? open : undefined"
        :aria-owns="expandable && open ? groupId : undefined"
        :aria-current="active ? 'page' : undefined"
        :tabindex="navTreeState.focusKey === item.key ? 0 : -1"
        class="flex h-full min-w-0 flex-1 items-center gap-2 outline-none"
        @keydown="onKeydown"
        @focus="navTreeState.focusKey = item.key"
        @click="tree?.navigate()"
      >
        <component :is="icon" :class="cn('size-4 shrink-0', iconTone)" :stroke-width="1.75" aria-hidden="true" />
        <span class="truncate">{{ item.name }}</span>
        <span
          v-if="item.draft"
          class="ml-auto shrink-0 rounded-full border border-warning/25 bg-warning/12 px-1.5 text-[0.625rem] leading-4 font-medium text-warning"
        >
          Draft
        </span>
      </Link>
    </div>

    <ul
      v-if="expandable && open"
      :id="groupId"
      role="group"
      class="relative mt-px ml-[0.6875rem] flex flex-col gap-px border-l border-sidebar-border pl-[0.3125rem]"
    >
      <NavTreeItem v-for="child in children" :key="child.key" :item="child" :level="level + 1" />

      <li v-if="isBook && status === 'error'" role="none" class="flex h-[1.875rem] items-center gap-2 pl-6 text-xs text-muted-foreground">
        <span class="truncate">Couldn’t load this book.</span>
        <button
          type="button"
          class="inline-flex items-center gap-1 rounded-sm font-medium text-foreground outline-none hover:underline focus-visible:ring-2 focus-visible:ring-sidebar-ring/60"
          @click="retry"
        >
          <RotateCw class="size-3" aria-hidden="true" />
          Retry
        </button>
      </li>
      <li
        v-else-if="isBook && status === 'ready' && children.length === 0"
        role="none"
        class="flex h-[1.875rem] items-center pl-6 text-xs text-muted-foreground/80"
      >
        No pages yet
      </li>
      <li
        v-else-if="isBook && status === 'loading' && children.length === 0"
        role="none"
        class="flex flex-col gap-2 py-2 pr-2 pl-6"
        aria-hidden="true"
      >
        <span class="shimmer h-3 w-4/5 rounded-sm bg-sidebar-accent" />
        <span class="shimmer h-3 w-3/5 rounded-sm bg-sidebar-accent" />
        <span class="shimmer h-3 w-2/3 rounded-sm bg-sidebar-accent" />
      </li>
    </ul>
  </li>
</template>
