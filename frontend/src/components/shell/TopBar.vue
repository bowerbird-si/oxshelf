<script setup lang="ts">
import { computed, type Component } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  BookText,
  ChevronRight,
  FileText,
  FolderClosed,
  LibraryBig,
  Moon,
  PanelLeft,
  Search,
  Sun,
} from 'lucide-vue-next';
import { Button, Tooltip } from '@/components/ui';
import { useTheme } from '@/composables/useTheme';
import { cn, mountUrl } from '@/lib/utils';
import type { BreadcrumbItem } from '@/types/inertia';
import { modKey } from './platform';
import UserMenu from './UserMenu.vue';

const props = defineProps<{
  breadcrumbs?: BreadcrumbItem[];
  /** Shown as the only crumb when no trail is given. */
  title?: string;
  sidebarOpen?: boolean;
}>();

const emit = defineEmits<{
  'toggle-sidebar': [];
  search: [];
}>();

const { isDark, toggleTheme } = useTheme();

const trail = computed<BreadcrumbItem[]>(() => {
  if (props.breadcrumbs?.length) return props.breadcrumbs;
  return props.title ? [{ label: props.title, current: true }] : [];
});

const KIND_ICONS: Record<string, { icon: Component; tone: string }> = {
  shelf: { icon: LibraryBig, tone: 'text-shelf' },
  bookshelf: { icon: LibraryBig, tone: 'text-shelf' },
  book: { icon: BookText, tone: 'text-book' },
  chapter: { icon: FolderClosed, tone: 'text-chapter' },
  page: { icon: FileText, tone: 'text-page' },
};

function kindOf(crumb: BreadcrumbItem): { icon: Component; tone: string } | null {
  return crumb.kind ? (KIND_ICONS[crumb.kind] ?? null) : null;
}

function isCurrent(crumb: BreadcrumbItem, index: number): boolean {
  return crumb.current === true || index === trail.value.length - 1;
}
</script>

<template>
  <header
    class="sticky top-0 z-20 flex h-13 shrink-0 items-center gap-2 border-b bg-background/80 px-3 backdrop-blur-md supports-[backdrop-filter]:bg-background/72 sm:px-4 print:hidden"
  >
    <Tooltip
      :content="props.sidebarOpen ? 'Hide sidebar' : 'Show sidebar'"
      :keys="[modKey, '\\']"
      class="max-lg:hidden"
    >
      <Button
        variant="ghost"
        size="icon-sm"
        :class="cn('-ml-1 shrink-0', props.sidebarOpen && 'lg:hidden')"
        aria-label="Toggle sidebar"
        @click="emit('toggle-sidebar')"
      >
        <PanelLeft aria-hidden="true" />
      </Button>
    </Tooltip>

    <nav v-if="trail.length" aria-label="Breadcrumb" class="min-w-0 flex-1">
      <ol class="flex min-w-0 items-center text-[0.8125rem]">
        <li
          v-for="(crumb, index) in trail"
          :key="`${index}-${crumb.label}`"
          :class="
            cn(
              'items-center',
              index === trail.length - 1 ? 'flex min-w-0' : 'hidden shrink-0 sm:flex',
            )
          "
        >
          <ChevronRight
            v-if="index > 0"
            class="mx-0.5 hidden size-3.5 shrink-0 text-muted-foreground/45 sm:block"
            aria-hidden="true"
          />
          <span
            v-if="isCurrent(crumb, index) || !crumb.url"
            :aria-current="isCurrent(crumb, index) ? 'page' : undefined"
            :class="
              cn(
                'flex min-w-0 items-center gap-1.5 px-1.5 py-1',
                isCurrent(crumb, index) ? 'font-medium text-foreground' : 'text-muted-foreground',
              )
            "
          >
            <component
              :is="kindOf(crumb)?.icon"
              v-if="kindOf(crumb)"
              :class="cn('size-3.5 shrink-0', kindOf(crumb)?.tone)"
              :stroke-width="1.75"
              aria-hidden="true"
            />
            <span class="truncate">{{ crumb.label }}</span>
          </span>
          <Link
            v-else
            :href="mountUrl(crumb.url)"
            class="flex max-w-44 min-w-0 items-center gap-1.5 rounded-md px-1.5 py-1 text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
          >
            <component
              :is="kindOf(crumb)?.icon"
              v-if="kindOf(crumb)"
              :class="cn('size-3.5 shrink-0', kindOf(crumb)?.tone)"
              :stroke-width="1.75"
              aria-hidden="true"
            />
            <span class="truncate">{{ crumb.label }}</span>
          </Link>
        </li>
      </ol>
    </nav>
    <div v-else class="flex-1" />

    <div class="flex shrink-0 items-center gap-1">
      <div v-if="$slots.actions" class="flex items-center gap-1.5 pr-1">
        <slot name="actions" />
      </div>

      <Tooltip content="Search" :keys="[modKey, 'K']">
        <Button
          variant="ghost"
          size="icon-sm"
          :class="cn(props.sidebarOpen && 'lg:hidden')"
          aria-label="Search"
          @click="emit('search')"
        >
          <Search aria-hidden="true" />
        </Button>
      </Tooltip>

      <Tooltip :content="isDark ? 'Switch to light theme' : 'Switch to dark theme'">
        <Button
          variant="ghost"
          size="icon-sm"
          :aria-label="isDark ? 'Switch to light theme' : 'Switch to dark theme'"
          :aria-pressed="isDark"
          @click="toggleTheme()"
        >
          <Sun v-if="isDark" aria-hidden="true" />
          <Moon v-else aria-hidden="true" />
        </Button>
      </Tooltip>

      <div class="pl-1">
        <UserMenu />
      </div>
    </div>
  </header>
</template>
