<script setup lang="ts">
import { ref } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  BookOpen,
  Copy,
  LayoutGrid,
  Link2,
  List,
  MoreHorizontal,
  Pencil,
  Plus,
  Shield,
  Star,
  Trash2,
} from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useToast } from '@/composables/useToast';
import { apiJson, softHueClass } from '@/lib/utils';

interface ShelfBook {
  id: number;
  name: string;
  monogram: string;
  description: string;
  url: string;
  cover_url: string;
  hue: string;
  updated_relative: string;
}

const props = defineProps<{
  pageTitle?: string;
  shell?: { newUrl?: string | null; newLabel?: string };
  screen: {
    id: number;
    name: string;
    description: string;
    cover_url?: string;
    author_name: string;
    updated_relative: string;
    tags: Array<{ name: string; value: string; label: string; url: string }>;
    reference_count: number;
    references_url: string;
    view_mode: string;
    is_favourite?: boolean;
    can_edit?: boolean;
    edit_url?: string;
    can_permissions?: boolean;
    permissions_url?: string;
    can_copy?: boolean;
    copy_url?: string;
    can_delete?: boolean;
    delete_url?: string;
    books: ShelfBook[];
  };
}>();

const { isGuest } = useAuth();
const toast = useToast();

const viewMode = ref<'grid' | 'table'>(props.screen.view_mode === 'grid' ? 'grid' : 'table');
const isFavourite = ref(Boolean(props.screen.is_favourite));
const favBusy = ref(false);

async function toggleFavourite(): Promise<void> {
  if (isGuest.value || favBusy.value) return;
  favBusy.value = true;
  try {
    const res = await apiJson<{ active: boolean }>('/ajax/ui/favourites/toggle', {
      method: 'POST',
      body: { type: 'shelf', id: props.screen.id },
    });
    isFavourite.value = res.active;
    toast.success(res.active ? 'Added shelf to favourites' : 'Removed shelf from favourites');
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not update favourite.');
  } finally {
    favBusy.value = false;
  }
}
</script>

<template>
  <AppLayout :title="props.pageTitle || props.screen.name" active-nav="library">
    <template #actions>
      <Button
        v-if="!isGuest"
        variant="ghost"
        size="icon-sm"
        :aria-label="isFavourite ? 'Remove from favourites' : 'Add to favourites'"
        :aria-pressed="isFavourite"
        :disabled="favBusy"
        @click="toggleFavourite"
      >
        <Star
          class="size-4"
          :class="isFavourite ? 'fill-warning text-warning' : ''"
          aria-hidden="true"
        />
      </Button>

      <Button v-if="props.shell?.newUrl" size="sm" as-child>
        <Link :href="props.shell.newUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          {{ props.shell.newLabel || 'New book' }}
        </Link>
      </Button>

      <DropdownMenu v-if="props.screen.can_edit || props.screen.can_copy || props.screen.can_permissions || props.screen.can_delete">
        <DropdownMenuTrigger as-child>
          <Button variant="outline" size="icon-sm" aria-label="Shelf actions">
            <MoreHorizontal class="size-4" aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem v-if="props.screen.can_edit && props.screen.edit_url" as-child>
            <Link :href="props.screen.edit_url">
              <Pencil class="size-3.5" aria-hidden="true" />
              Edit shelf
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_copy && props.screen.copy_url" as-child>
            <Link :href="props.screen.copy_url">
              <Copy class="size-3.5" aria-hidden="true" />
              Copy shelf
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_permissions && props.screen.permissions_url" as-child>
            <Link :href="props.screen.permissions_url">
              <Shield class="size-3.5" aria-hidden="true" />
              Permissions
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.reference_count > 0" as-child>
            <Link :href="props.screen.references_url">
              <Link2 class="size-3.5" aria-hidden="true" />
              References ({{ props.screen.reference_count }})
            </Link>
          </DropdownMenuItem>
          <template v-if="props.screen.can_delete && props.screen.delete_url">
            <DropdownMenuSeparator />
            <DropdownMenuItem class="text-destructive focus:text-destructive" as-child>
              <Link :href="props.screen.delete_url">
                <Trash2 class="size-3.5" aria-hidden="true" />
                Delete shelf
              </Link>
            </DropdownMenuItem>
          </template>
        </DropdownMenuContent>
      </DropdownMenu>
    </template>

    <div class="flex flex-col gap-6">
      <!-- Shelf Header -->
      <header class="flex flex-col gap-3 border-b pb-6">
        <div class="flex flex-wrap items-start justify-between gap-4">
          <div class="flex flex-col gap-2">
            <h1 class="text-2xl font-semibold tracking-[-0.025em] sm:text-3xl">
              {{ props.screen.name }}
            </h1>
            <p v-if="props.screen.description" class="max-w-2xl text-sm leading-relaxed text-muted-foreground">
              {{ props.screen.description }}
            </p>
            <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
              <span v-if="props.screen.author_name">Updated by {{ props.screen.author_name }}</span>
              <span>{{ props.screen.updated_relative }}</span>
              <span>· {{ props.screen.books.length }} {{ props.screen.books.length === 1 ? 'book' : 'books' }}</span>
              <Link
                v-if="props.screen.reference_count > 0"
                :href="props.screen.references_url"
                class="inline-flex items-center gap-1 hover:text-foreground"
              >
                · <Link2 class="size-3" aria-hidden="true" />
                {{ props.screen.reference_count }} references
              </Link>
            </div>
            <div v-if="props.screen.tags.length" class="flex flex-wrap gap-1.5 pt-1">
              <Link v-for="tag in props.screen.tags" :key="tag.label" :href="tag.url">
                <Badge variant="outline">{{ tag.label }}</Badge>
              </Link>
            </div>
          </div>

          <div class="inline-flex items-center rounded-md border bg-card p-0.5 shadow-xs">
            <Button
              :variant="viewMode === 'table' ? 'secondary' : 'ghost'"
              size="icon-xs"
              aria-label="List view"
              @click="viewMode = 'table'"
            >
              <List class="size-3.5" aria-hidden="true" />
            </Button>
            <Button
              :variant="viewMode === 'grid' ? 'secondary' : 'ghost'"
              size="icon-xs"
              aria-label="Grid view"
              @click="viewMode = 'grid'"
            >
              <LayoutGrid class="size-3.5" aria-hidden="true" />
            </Button>
          </div>
        </div>
      </header>

      <EmptyState
        v-if="props.screen.books.length === 0"
        :icon="BookOpen"
        title="No books on this shelf"
        description="Add a new book or assign existing books to this shelf."
      >
        <Button v-if="props.shell?.newUrl" size="sm" as-child>
          <Link :href="props.shell.newUrl">
            <Plus class="size-3.5" aria-hidden="true" />
            New book
          </Link>
        </Button>
      </EmptyState>

      <!-- List View -->
      <Card v-else-if="viewMode === 'table'" class="divide-y divide-border/70">
        <Link
          v-for="book in props.screen.books"
          :key="book.id"
          :href="book.url"
          class="group flex items-center justify-between gap-4 px-5 py-3.5 transition-colors hover:bg-muted/35"
        >
          <div class="flex min-w-0 items-center gap-3.5">
            <div v-if="book.cover_url" class="size-10 shrink-0 overflow-hidden rounded-md border bg-muted">
              <img :src="book.cover_url" :alt="book.name" class="size-full object-cover" />
            </div>
            <div
              v-else
              :class="[
                'flex size-10 shrink-0 items-center justify-center rounded-md text-xs font-semibold',
                softHueClass(book.id),
              ]"
            >
              {{ book.monogram }}
            </div>
            <div class="min-w-0">
              <div class="truncate font-medium text-foreground group-hover:text-primary">
                {{ book.name }}
              </div>
              <p v-if="book.description" class="truncate text-xs text-muted-foreground">
                {{ book.description }}
              </p>
            </div>
          </div>
          <span class="shrink-0 text-xs text-muted-foreground whitespace-nowrap">
            {{ book.updated_relative }}
          </span>
        </Link>
      </Card>

      <!-- Grid View -->
      <div v-else class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
        <Card
          v-for="book in props.screen.books"
          :key="book.id"
          class="group overflow-hidden transition-colors hover:border-border-strong"
        >
          <Link :href="book.url" class="block">
            <div class="aspect-[16/9] w-full overflow-hidden border-b bg-muted/50">
              <img
                v-if="book.cover_url"
                :src="book.cover_url"
                :alt="book.name"
                class="size-full object-cover transition-transform duration-300 group-hover:scale-[1.02]"
              />
              <div
                v-else
                :class="[
                  'flex size-full items-center justify-center text-3xl font-bold',
                  softHueClass(book.id),
                ]"
              >
                {{ book.monogram }}
              </div>
            </div>
            <CardContent class="flex flex-col gap-1.5 p-4">
              <h2 class="line-clamp-1 text-base font-semibold text-foreground group-hover:text-primary">
                {{ book.name }}
              </h2>
              <p v-if="book.description" class="line-clamp-2 text-xs text-muted-foreground">
                {{ book.description }}
              </p>
              <span class="pt-1 text-xs text-muted-foreground">{{ book.updated_relative }}</span>
            </CardContent>
          </Link>
        </Card>
      </div>
    </div>
  </AppLayout>
</template>
