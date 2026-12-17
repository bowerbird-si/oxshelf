<script setup lang="ts">
import { Sheet } from '@/components/ui';
import { cn } from '@/lib/utils';
import SidebarPanel from './SidebarPanel.vue';

/**
 * Application sidebar: a 264px collapsible column on desktop and a slide-over
 * drawer below the `lg` breakpoint. Both render the same panel, and the tree
 * state they show is shared (see `navTree.ts`).
 */
const props = defineProps<{
  activeNav?: string | null;
  activeShelfId?: number | null;
  activeBookId?: number | null;
  activeChapterId?: number | null;
  activePageId?: number | null;
}>();

const emit = defineEmits<{ search: [] }>();

/** Desktop: expanded or collapsed. */
const open = defineModel<boolean>('open', { default: true });
/** Mobile: drawer visibility. */
const mobileOpen = defineModel<boolean>('mobileOpen', { default: false });

function searchFromDrawer(): void {
  mobileOpen.value = false;
  emit('search');
}
</script>

<template>
  <aside
    aria-label="Sidebar"
    :data-state="open ? 'open' : 'closed'"
    :inert="!open"
    :class="
      cn(
        'sticky top-0 z-30 hidden h-dvh shrink-0 overflow-hidden transition-[width] duration-200 ease-out-quint lg:block',
        open ? 'w-66' : 'w-0',
      )
    "
  >
    <div class="h-full w-66 border-r border-sidebar-border">
      <SidebarPanel
        collapsible
        :active-nav="props.activeNav"
        :active-shelf-id="props.activeShelfId"
        :active-book-id="props.activeBookId"
        :active-chapter-id="props.activeChapterId"
        :active-page-id="props.activePageId"
        @search="emit('search')"
        @collapse="open = false"
      />
    </div>
  </aside>

  <Sheet
    v-model:open="mobileOpen"
    side="left"
    title="Navigation"
    description="Browse shelves, books and pages."
    hide-header
    class="w-[min(18.5rem,calc(100vw-3rem))] border-sidebar-border lg:hidden"
    body-class="overflow-hidden"
  >
    <SidebarPanel
      :active-nav="props.activeNav"
      :active-shelf-id="props.activeShelfId"
      :active-book-id="props.activeBookId"
      :active-chapter-id="props.activeChapterId"
      :active-page-id="props.activePageId"
      @search="searchFromDrawer"
      @navigate="mobileOpen = false"
    />
  </Sheet>
</template>
