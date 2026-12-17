<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue';
import { Head, router, usePage } from '@inertiajs/vue3';
import { useEventListener, useLocalStorage, useMediaQuery } from '@vueuse/core';
import { ConfigProvider } from 'reka-ui';
import { TooltipProvider, cspNonce } from '@/components/ui';
import AppSidebar from '@/components/shell/AppSidebar.vue';
import CommandPalette from '@/components/shell/CommandPalette.vue';
import FlashToaster from '@/components/shell/FlashToaster.vue';
import TopBar from '@/components/shell/TopBar.vue';
import { useBrandColors } from '@/components/shell/brand';
import { isModEvent, isTypingTarget } from '@/components/shell/platform';
import { useAuth } from '@/composables/useAuth';
import { useTheme } from '@/composables/useTheme';
import { cn, mountUrl } from '@/lib/utils';
import type { BreadcrumbItem, SharedProps } from '@/types/inertia';

/**
 * The application shell: sidebar, top bar, command palette and toasts around
 * a page. Every prop falls back to the matching shared Inertia prop, so a
 * page can simply write `<AppLayout>…</AppLayout>`.
 */
const props = withDefaults(
  defineProps<{
    title?: string;
    breadcrumbs?: BreadcrumbItem[];
    activeNav?: string;
    activeShelfId?: number | null;
    activeBookId?: number | null;
    activeChapterId?: number | null;
    activePageId?: number | null;
    /** Drop the centred content column and its padding (editor, graph). */
    fullBleed?: boolean;
  }>(),
  {
    // `undefined` (not Vue's boolean/null casting) means "use the shared prop".
    title: undefined,
    breadcrumbs: undefined,
    activeNav: undefined,
    activeShelfId: undefined,
    activeBookId: undefined,
    activeChapterId: undefined,
    activePageId: undefined,
  },
);

const page = usePage<SharedProps>();
const { app } = useAuth();
const { isDark } = useTheme();

const title = computed(() => props.title ?? page.props.pageTitle);
const breadcrumbs = computed(() => props.breadcrumbs ?? page.props.breadcrumbs ?? []);
const activeNav = computed(() => props.activeNav ?? page.props.activeNav ?? null);
const activeShelfId = computed(() =>
  props.activeShelfId !== undefined ? props.activeShelfId : (page.props.activeShelfId ?? null),
);
const activeBookId = computed(() =>
  props.activeBookId !== undefined ? props.activeBookId : (page.props.activeBookId ?? null),
);
const activeChapterId = computed(() =>
  props.activeChapterId !== undefined ? props.activeChapterId : (page.props.activeChapterId ?? null),
);
const activePageId = computed(() =>
  props.activePageId !== undefined ? props.activePageId : (page.props.activePageId ?? null),
);

const footerLinks = computed(() => app.value?.footerLinks ?? []);
const nonce = cspNonce();

useBrandColors(app, isDark);

// Sidebar: collapsed state is a per-viewer preference; the drawer is transient.
const sidebarOpen = useLocalStorage('oxshelf:sidebar-open', true);
const mobileNavOpen = ref(false);
const paletteOpen = ref(false);
const isDesktop = useMediaQuery('(min-width: 1024px)');

function toggleSidebar(): void {
  if (isDesktop.value) sidebarOpen.value = !sidebarOpen.value;
  else mobileNavOpen.value = !mobileNavOpen.value;
}

function openPalette(): void {
  mobileNavOpen.value = false;
  paletteOpen.value = true;
}

useEventListener(window, 'keydown', (event: KeyboardEvent) => {
  if (event.defaultPrevented || event.isComposing) return;
  if (isModEvent(event)) {
    const key = event.key.toLowerCase();
    if (key === 'k') {
      event.preventDefault();
      if (paletteOpen.value) paletteOpen.value = false;
      else openPalette();
    } else if (key === '\\') {
      event.preventDefault();
      toggleSidebar();
    }
    return;
  }
  if (event.key === '/' && !event.ctrlKey && !event.metaKey && !event.altKey && !isTypingTarget(event.target)) {
    event.preventDefault();
    openPalette();
  }
});

// Overlays never outlive the page they were opened on.
const stopListening = router.on('start', () => {
  mobileNavOpen.value = false;
  paletteOpen.value = false;
});
onBeforeUnmount(stopListening);
</script>

<template>
  <Head v-if="title" :title="title" />

  <ConfigProvider :nonce="nonce">
    <TooltipProvider>
      <a
        href="#main-content"
        class="sr-only z-[90] rounded-md bg-primary px-3 py-2 text-sm font-medium text-primary-foreground shadow-overlay focus:not-sr-only focus:fixed focus:top-3 focus:left-3"
      >
        Skip to content
      </a>

      <div class="flex min-h-dvh bg-background text-foreground">
        <AppSidebar
          v-model:open="sidebarOpen"
          v-model:mobile-open="mobileNavOpen"
          :active-nav="activeNav"
          :active-shelf-id="activeShelfId"
          :active-book-id="activeBookId"
          :active-chapter-id="activeChapterId"
          :active-page-id="activePageId"
          @search="openPalette"
        />

        <div class="flex min-w-0 flex-1 flex-col">
          <TopBar
            :breadcrumbs="breadcrumbs"
            :title="title"
            :sidebar-open="sidebarOpen"
            @toggle-sidebar="toggleSidebar"
            @search="openPalette"
          >
            <template v-if="$slots.actions" #actions>
              <slot name="actions" />
            </template>
          </TopBar>

          <main
            id="main-content"
            tabindex="-1"
            :class="
              cn(
                'flex-1 outline-none',
                props.fullBleed
                  ? 'flex min-h-0 flex-col'
                  : 'mx-auto w-full max-w-6xl px-4 py-6 sm:px-6 sm:py-8 lg:px-10',
              )
            "
          >
            <slot />
          </main>

          <footer
            v-if="footerLinks.length && !props.fullBleed"
            class="mx-auto w-full max-w-6xl px-4 sm:px-6 lg:px-10 print:hidden"
          >
            <div class="flex flex-wrap items-center gap-x-5 gap-y-1 border-t py-4 text-xs text-muted-foreground">
              <a
                v-for="link in footerLinks"
                :key="`${link.label}-${link.url}`"
                :href="mountUrl(link.url)"
                class="rounded-sm outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
              >
                {{ link.label }}
              </a>
            </div>
          </footer>
        </div>
      </div>

      <CommandPalette v-model:open="paletteOpen" />
      <FlashToaster />
    </TooltipProvider>
  </ConfigProvider>
</template>
