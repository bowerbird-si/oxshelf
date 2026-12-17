<script setup lang="ts">
import { computed, onMounted, ref, type Component } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  Clock,
  House,
  LibraryBig,
  LogIn,
  PanelLeftClose,
  Plus,
  Search,
  Settings,
  SquareTerminal,
  Star,
  Tags,
  Trash2,
  Waypoints,
} from 'lucide-vue-next';
import { Kbd, Tooltip } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { cn, mountUrl } from '@/lib/utils';
import BrandMark from './BrandMark.vue';
import NavTree from './NavTree.vue';
import { navTreeState } from './navTree';
import { modKey } from './platform';

const props = defineProps<{
  activeNav?: string | null;
  activeShelfId?: number | null;
  activeBookId?: number | null;
  activeChapterId?: number | null;
  activePageId?: number | null;
  /** Shows the collapse control (desktop sidebar only). */
  collapsible?: boolean;
}>();

const emit = defineEmits<{
  search: [];
  collapse: [];
  navigate: [];
}>();

const { app, user, isGuest, can } = useAuth();

interface NavItem {
  key: string;
  label: string;
  href: string;
  icon: Component;
}

const primary = computed<NavItem[]>(() => {
  const items: NavItem[] = [
    { key: 'home', label: 'Home', href: '/', icon: House },
    { key: 'library', label: 'Library', href: '/books', icon: LibraryBig },
    { key: 'recent', label: 'Recent', href: '/pages/recently-updated', icon: Clock },
    { key: 'graph', label: 'Graph', href: '/graph', icon: Waypoints },
  ];
  if (!isGuest.value) {
    items.push({ key: 'favourites', label: 'Favourites', href: '/favourites', icon: Star });
  }
  items.push({ key: 'tags', label: 'Tags', href: '/tags', icon: Tags });
  if (can('settings-manage') && can('restrictions-manage-all')) {
    items.push({ key: 'recycle-bin', label: 'Recycle Bin', href: '/settings/recycle-bin', icon: Trash2 });
  }
  return items;
});

const showName = computed(() => !app.value?.logo || app.value?.nameInHeader !== false);
const canCreateBook = computed(() => can('book-create-all'));

const rowClass =
  'group/nav flex h-8 items-center gap-2.5 rounded-md px-2 text-[0.8125rem] text-sidebar-foreground outline-none transition-colors hover:bg-sidebar-accent/70 hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring/60 aria-[current=page]:bg-sidebar-accent aria-[current=page]:font-medium aria-[current=page]:text-sidebar-accent-foreground';
const iconClass =
  'size-4 shrink-0 text-muted-foreground transition-colors group-hover/nav:text-sidebar-accent-foreground group-aria-[current=page]/nav:text-primary';

// The tree's scroll offset survives navigation (layouts remount per visit).
const scroller = ref<HTMLElement | null>(null);
onMounted(() => {
  if (scroller.value) scroller.value.scrollTop = navTreeState.scrollTop;
});
function onScroll(event: Event): void {
  navTreeState.scrollTop = (event.currentTarget as HTMLElement).scrollTop;
}
</script>

<template>
  <div class="flex h-full flex-col bg-sidebar text-sidebar-foreground">
    <!-- Brand -->
    <div class="flex h-13 shrink-0 items-center gap-1 pr-2 pl-3">
      <Link
        :href="mountUrl('/')"
        class="-ml-1 flex min-w-0 flex-1 items-center gap-2.5 rounded-md px-1 py-1 outline-none focus-visible:ring-2 focus-visible:ring-sidebar-ring/60"
        @click="emit('navigate')"
      >
        <BrandMark :logo="app?.logo" :name="app?.name" />
        <span
          v-if="showName"
          class="truncate text-[0.9375rem] font-semibold tracking-[-0.015em] text-foreground"
        >
          {{ app?.name ?? 'OxShelf' }}
        </span>
      </Link>
      <Tooltip v-if="props.collapsible" content="Collapse sidebar" :keys="[modKey, '\\']" side="right">
        <button
          type="button"
          class="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-sidebar-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring/60"
          aria-label="Collapse sidebar"
          @click="emit('collapse')"
        >
          <PanelLeftClose class="size-4" aria-hidden="true" />
        </button>
      </Tooltip>
    </div>

    <!-- Search -->
    <div class="shrink-0 px-3 pb-3">
      <button
        type="button"
        class="flex h-8 w-full items-center gap-2 rounded-md border border-sidebar-border bg-card/70 pr-1.5 pl-2.5 text-[0.8125rem] text-muted-foreground shadow-xs outline-none transition-colors hover:border-border-strong hover:text-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 dark:bg-input/20"
        aria-haspopup="dialog"
        aria-keyshortcuts="Meta+K Control+K"
        @click="emit('search')"
      >
        <Search class="size-3.5 shrink-0" aria-hidden="true" />
        <span class="flex-1 truncate text-left">Search…</span>
        <span class="flex items-center gap-0.5" aria-hidden="true">
          <Kbd>{{ modKey }}</Kbd>
          <Kbd>K</Kbd>
        </span>
      </button>
    </div>

    <!-- Primary navigation -->
    <nav aria-label="Primary" class="shrink-0 px-2">
      <ul class="flex flex-col gap-px">
        <li v-for="item in primary" :key="item.key">
          <Link
            :href="mountUrl(item.href)"
            :aria-current="props.activeNav === item.key ? 'page' : undefined"
            :class="rowClass"
            @click="emit('navigate')"
          >
            <component :is="item.icon" :class="iconClass" :stroke-width="1.75" aria-hidden="true" />
            <span class="truncate">{{ item.label }}</span>
          </Link>
        </li>
      </ul>
    </nav>

    <!-- Content tree -->
    <div class="mt-4 flex min-h-0 flex-1 flex-col">
      <div class="flex h-7 shrink-0 items-center justify-between pr-2 pl-4">
        <span class="text-[0.6875rem] font-medium tracking-wide text-muted-foreground/90 uppercase">
          Shelves
        </span>
        <Tooltip v-if="canCreateBook" content="New book" side="right">
          <Link
            :href="mountUrl('/create-book')"
            class="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-sidebar-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring/60"
            aria-label="New book"
            @click="emit('navigate')"
          >
            <Plus class="size-3.5" aria-hidden="true" />
          </Link>
        </Tooltip>
      </div>
      <div
        ref="scroller"
        class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pt-0.5 pb-4"
        @scroll.passive="onScroll"
      >
        <NavTree
          :active-shelf-id="props.activeShelfId"
          :active-book-id="props.activeBookId"
          :active-chapter-id="props.activeChapterId"
          :active-page-id="props.activePageId"
          @navigate="emit('navigate')"
        />
      </div>
    </div>

    <!-- Footer -->
    <div class="shrink-0 border-t border-sidebar-border px-2 py-2">
      <ul class="flex flex-col gap-px">
        <li v-if="user?.can_settings">
          <Link
            :href="mountUrl('/settings')"
            :aria-current="props.activeNav === 'settings' ? 'page' : undefined"
            :class="rowClass"
            @click="emit('navigate')"
          >
            <Settings :class="iconClass" :stroke-width="1.75" aria-hidden="true" />
            <span class="truncate">Settings</span>
          </Link>
        </li>
        <li>
          <!-- The API reference is a standalone document, not an Inertia page. -->
          <a :href="mountUrl('/api/docs')" :class="rowClass">
            <SquareTerminal :class="iconClass" :stroke-width="1.75" aria-hidden="true" />
            <span class="truncate">API Docs</span>
            <span
              v-if="app?.version"
              class="ml-auto shrink-0 font-mono text-[0.625rem] text-muted-foreground/70 tabular-nums"
            >
              v{{ app.version }}
            </span>
          </a>
        </li>
        <li v-if="isGuest">
          <Link :href="mountUrl('/login')" :class="cn(rowClass, 'text-foreground')" @click="emit('navigate')">
            <LogIn :class="iconClass" :stroke-width="1.75" aria-hidden="true" />
            <span class="truncate">Sign In</span>
          </Link>
        </li>
      </ul>
    </div>
  </div>
</template>
