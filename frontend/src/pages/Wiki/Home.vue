<script setup lang="ts">
import { computed } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  ArrowRight,
  BookOpen,
  Clock,
  FileEdit,
  FileText,
  FolderClosed,
  FolderOpen,
  History,
  Library,
  LibraryBig,
  Plus,
  Waypoints,
} from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle, EmptyState } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { mountUrl } from '@/lib/utils';

interface HomeItem {
  id: number;
  name: string;
  url: string;
  updated_relative: string;
}

const props = defineProps<{
  pageTitle?: string;
  shell?: {
    newUrl?: string | null;
    newLabel?: string;
  };
  screen: {
    drafts: HomeItem[];
    recently_updated: HomeItem[];
    recents_heading: string;
    recents: HomeItem[];
  };
}>();

const { user, isGuest, app, can } = useAuth();

const greeting = computed(() => {
  const hour = new Date().getHours();
  const salutation = hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening';
  if (!isGuest.value && user.value?.name) {
    const first = user.value.name.split(/\s+/)[0];
    return `${salutation}, ${first}`;
  }
  return `Welcome to ${app.value?.name || 'OxShelf'}`;
});

/** The recents list mixes entity kinds; the path says which one a row is. */
function recentIcon(url: string) {
  if (/\/page\//u.test(url)) return FileText;
  if (/\/chapter\//u.test(url)) return FolderClosed;
  if (/\/shelves\//u.test(url)) return LibraryBig;
  return BookOpen;
}

const canCreateBook = computed(() => can('book-create-all') || can('book-create-own'));
const canCreateShelf = computed(() => can('bookshelf-create-all') || can('bookshelf-create-own'));
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Home'" active-nav="home">
    <template #actions>
      <Button v-if="props.shell?.newUrl" size="sm" as-child>
        <Link :href="props.shell.newUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          {{ props.shell.newLabel || 'New book' }}
        </Link>
      </Button>
    </template>

    <div class="flex flex-col gap-8">
      <!-- Hero greeting -->
      <section class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
        <div class="flex flex-col gap-1.5">
          <h1 class="text-2xl font-semibold tracking-[-0.025em] text-foreground sm:text-[1.75rem]">
            {{ greeting }}
          </h1>
          <p class="text-sm text-muted-foreground">
            Pick up where you left off or explore your workspace library.
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/books')">
              <Library class="size-3.5" aria-hidden="true" />
              Browse Library
            </Link>
          </Button>
          <Button variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/graph')">
              <Waypoints class="size-3.5" aria-hidden="true" />
              Graph
            </Link>
          </Button>
          <Button v-if="canCreateShelf" variant="outline" size="sm" as-child>
            <Link :href="mountUrl('/create-shelf')">
              <FolderOpen class="size-3.5" aria-hidden="true" />
              New shelf
            </Link>
          </Button>
        </div>
      </section>

      <!-- Active Drafts banner section (shown when member has unfinished drafts) -->
      <section v-if="props.screen.drafts.length > 0">
        <Card>
          <CardHeader class="flex flex-row items-center justify-between pb-3">
            <div class="flex items-center gap-2">
              <FileEdit class="size-4 text-warning" aria-hidden="true" />
              <CardTitle class="text-sm font-semibold">My drafts</CardTitle>
              <Badge variant="warning" size="sm">{{ props.screen.drafts.length }}</Badge>
            </div>
          </CardHeader>
          <CardContent class="pt-0">
            <div class="divide-y divide-border/70">
              <Link
                v-for="draft in props.screen.drafts"
                :key="draft.id"
                :href="draft.url"
                class="group flex items-center justify-between gap-3 py-2.5 text-sm transition-colors hover:text-primary"
              >
                <div class="flex min-w-0 items-center gap-2.5">
                  <span class="size-1.5 shrink-0 rounded-full bg-warning" aria-hidden="true" />
                  <span class="truncate font-medium text-foreground group-hover:text-primary">
                    {{ draft.name || 'Untitled draft' }}
                  </span>
                </div>
                <span class="shrink-0 text-xs text-muted-foreground">
                  {{ draft.updated_relative }}
                </span>
              </Link>
            </div>
          </CardContent>
        </Card>
      </section>

      <!-- Main 2-column workspace feed -->
      <div class="grid grid-cols-1 gap-6 lg:grid-cols-2">
        <!-- Recently Updated Pages -->
        <Card class="flex flex-col">
          <CardHeader class="flex flex-row items-center justify-between pb-3">
            <div class="flex items-center gap-2">
              <Clock class="size-4 text-muted-foreground" aria-hidden="true" />
              <CardTitle class="text-sm font-semibold">Recently updated</CardTitle>
            </div>
            <Link
              :href="mountUrl('/pages/recently-updated')"
              class="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
            >
              View all
              <ArrowRight class="size-3" aria-hidden="true" />
            </Link>
          </CardHeader>
          <CardContent class="flex-1 pt-0 pb-2.5">
            <div v-if="props.screen.recently_updated.length" class="divide-y divide-border/60">
              <Link
                v-for="item in props.screen.recently_updated"
                :key="item.id"
                :href="item.url"
                class="group flex items-center justify-between gap-3 rounded-sm py-2.5 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
              >
                <div class="flex min-w-0 items-center gap-2.5">
                  <FileText
                    class="size-4 shrink-0 text-muted-foreground/70 transition-colors group-hover:text-primary"
                    aria-hidden="true"
                  />
                  <span class="truncate font-medium text-foreground transition-colors group-hover:text-primary">
                    {{ item.name }}
                  </span>
                </div>
                <span class="shrink-0 text-xs text-muted-foreground tabular-nums">
                  {{ item.updated_relative }}
                </span>
              </Link>
            </div>
            <EmptyState
              v-else
              variant="plain"
              size="sm"
              :icon="FileText"
              title="No updated pages yet"
              description="Pages you create or edit will appear here."
            />
          </CardContent>
        </Card>

        <!-- Recently Viewed / Recent Books -->
        <Card class="flex flex-col">
          <CardHeader class="flex flex-row items-center justify-between pb-3">
            <div class="flex items-center gap-2">
              <History class="size-4 text-muted-foreground" aria-hidden="true" />
              <CardTitle class="text-sm font-semibold">
                {{ props.screen.recents_heading || 'Recently viewed' }}
              </CardTitle>
            </div>
            <Link
              :href="mountUrl('/books')"
              class="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
            >
              Library
              <ArrowRight class="size-3" aria-hidden="true" />
            </Link>
          </CardHeader>
          <CardContent class="flex-1 pt-0 pb-2.5">
            <div v-if="props.screen.recents.length" class="divide-y divide-border/60">
              <Link
                v-for="item in props.screen.recents"
                :key="item.id"
                :href="item.url"
                class="group flex items-center justify-between gap-3 rounded-sm py-2.5 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40"
              >
                <div class="flex min-w-0 items-center gap-2.5">
                  <component
                    :is="recentIcon(item.url)"
                    class="size-4 shrink-0 text-muted-foreground/70 transition-colors group-hover:text-primary"
                    aria-hidden="true"
                  />
                  <span class="truncate font-medium text-foreground transition-colors group-hover:text-primary">
                    {{ item.name }}
                  </span>
                </div>
                <span class="shrink-0 text-xs text-muted-foreground tabular-nums">
                  {{ item.updated_relative }}
                </span>
              </Link>
            </div>
            <EmptyState
              v-else
              variant="plain"
              size="sm"
              :icon="BookOpen"
              title="Nothing viewed yet"
              description="Open a book or page to build your recent trail."
            >
              <Button v-if="canCreateBook" size="sm" as-child>
                <Link :href="mountUrl('/create-book')">Create your first book</Link>
              </Button>
            </EmptyState>
          </CardContent>
        </Card>
      </div>
    </div>
  </AppLayout>
</template>
