<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  ArrowUpDown,
  BookOpen,
  ChevronRight,
  Copy,
  Download,
  FileEdit,
  FileText,
  FolderClosed,
  Link2,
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
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useToast } from '@/composables/useToast';
import { loadBook, navTreeState } from '@/components/shell/navTree';
import { apiJson } from '@/lib/utils';
import type { NavTreeNode } from '@/types/inertia';

interface BookChildItem {
  kind: string;
  kind_label: string;
  name: string;
  url: string;
  navigable: boolean;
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
    is_favourite?: boolean;
    can_create_page?: boolean;
    create_page_url?: string;
    can_create_chapter?: boolean;
    create_chapter_url?: string;
    can_edit?: boolean;
    edit_url?: string;
    sort_url?: string;
    can_copy?: boolean;
    copy_url?: string;
    can_permissions?: boolean;
    permissions_url?: string;
    can_delete?: boolean;
    delete_url?: string;
    can_export?: boolean;
    export_pdf_url?: string;
    export_md_url?: string;
    export_html_url?: string;
    export_txt_url?: string;
    export_zip_url?: string;
    items: BookChildItem[];
  };
}>();

const { isGuest } = useAuth();
const toast = useToast();

/*
 * Chapter sizes come from the sidebar's tree of this book, which is cached or
 * one small request away. Until it arrives the rows simply show no count.
 */
onMounted(() => void loadBook(props.screen.id));

function pathOf(url: string): string {
  try {
    return new URL(url, window.location.href).pathname.replace(/\/+$/u, '');
  } catch {
    return url;
  }
}

const countPages = (nodes: NavTreeNode[]): number =>
  nodes.reduce((sum, node) => sum + (node.kind === 'page' ? 1 : 0) + countPages(node.children ?? []), 0);

const tree = computed(() => {
  const entry = navTreeState.books[props.screen.id];
  return entry && entry.items.length ? entry.items : null;
});

const chapterPages = computed(() => {
  const sizes = new Map<string, number>();
  for (const node of tree.value ?? []) {
    if (node.kind === 'chapter') sizes.set(pathOf(node.url), countPages(node.children ?? []));
  }
  return sizes;
});

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;

/** "2 chapters · 5 pages" once the tree is known, the plain item count before. */
const summary = computed(() => {
  const chapters = props.screen.items.filter((item) => item.kind === 'chapter').length;
  if (!tree.value) return [plural(props.screen.items.length, 'item', 'items')];
  const parts = [plural(countPages(tree.value), 'page', 'pages')];
  if (chapters > 0) parts.unshift(plural(chapters, 'chapter', 'chapters'));
  return parts;
});

/** Right-hand note of a row: a chapter's size, otherwise when the page changed. */
function rowNote(item: BookChildItem): string {
  if (item.kind === 'chapter') {
    const count = chapterPages.value.get(pathOf(item.url));
    if (count !== undefined) return count === 0 ? 'No pages yet' : plural(count, 'page', 'pages');
  }
  // The server answers "recently" when it has no timestamp for a row.
  const when = item.updated_relative?.trim() ?? '';
  return when && when.toLowerCase() !== 'recently' ? when : '';
}
const isFavourite = ref(Boolean(props.screen.is_favourite));
const favBusy = ref(false);

async function toggleFavourite(): Promise<void> {
  if (isGuest.value || favBusy.value) return;
  favBusy.value = true;
  try {
    const res = await apiJson<{ active: boolean }>('/ajax/ui/favourites/toggle', {
      method: 'POST',
      body: { type: 'book', id: props.screen.id },
    });
    isFavourite.value = res.active;
    toast.success(res.active ? 'Added book to favourites' : 'Removed book from favourites');
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not update favourite.');
  } finally {
    favBusy.value = false;
  }
}
</script>

<template>
  <AppLayout :title="props.pageTitle || props.screen.name">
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

      <Button v-if="props.screen.can_create_chapter && props.screen.create_chapter_url" variant="outline" size="sm" as-child>
        <Link :href="props.screen.create_chapter_url">
          <FolderClosed class="size-3.5" aria-hidden="true" />
          New chapter
        </Link>
      </Button>

      <Button v-if="props.shell?.newUrl" size="sm" as-child>
        <Link :href="props.shell.newUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          New page
        </Link>
      </Button>

      <DropdownMenu>
        <DropdownMenuTrigger as-child>
          <Button variant="outline" size="icon-sm" aria-label="Book actions">
            <MoreHorizontal class="size-4" aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem v-if="props.screen.can_edit && props.screen.edit_url" as-child>
            <Link :href="props.screen.edit_url">
              <Pencil class="size-3.5" aria-hidden="true" />
              Edit book
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_edit && props.screen.sort_url" as-child>
            <Link :href="props.screen.sort_url">
              <ArrowUpDown class="size-3.5" aria-hidden="true" />
              Sort contents
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_copy && props.screen.copy_url" as-child>
            <Link :href="props.screen.copy_url">
              <Copy class="size-3.5" aria-hidden="true" />
              Copy book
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
          <template v-if="props.screen.can_export">
            <DropdownMenuSeparator />
            <DropdownMenuLabel>Export</DropdownMenuLabel>
            <DropdownMenuItem v-if="props.screen.export_pdf_url" as-child>
              <a :href="props.screen.export_pdf_url">
                <Download class="size-3.5" aria-hidden="true" />
                PDF Document
              </a>
            </DropdownMenuItem>
            <DropdownMenuItem v-if="props.screen.export_md_url" as-child>
              <a :href="props.screen.export_md_url">
                <Download class="size-3.5" aria-hidden="true" />
                Markdown
              </a>
            </DropdownMenuItem>
            <DropdownMenuItem v-if="props.screen.export_html_url" as-child>
              <a :href="props.screen.export_html_url">
                <Download class="size-3.5" aria-hidden="true" />
                Contained HTML
              </a>
            </DropdownMenuItem>
            <DropdownMenuItem v-if="props.screen.export_zip_url" as-child>
              <a :href="props.screen.export_zip_url">
                <Download class="size-3.5" aria-hidden="true" />
                Portable ZIP
              </a>
            </DropdownMenuItem>
          </template>
          <template v-if="props.screen.can_delete && props.screen.delete_url">
            <DropdownMenuSeparator />
            <DropdownMenuItem class="text-destructive focus:text-destructive" as-child>
              <Link :href="props.screen.delete_url">
                <Trash2 class="size-3.5" aria-hidden="true" />
                Delete book
              </Link>
            </DropdownMenuItem>
          </template>
        </DropdownMenuContent>
      </DropdownMenu>
    </template>

    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <header class="flex flex-col gap-3 border-b pb-6">
        <div class="flex items-start gap-4">
          <div
            v-if="props.screen.cover_url"
            class="hidden size-16 shrink-0 overflow-hidden rounded-lg border bg-muted sm:block"
          >
            <img :src="props.screen.cover_url" :alt="props.screen.name" class="size-full object-cover" />
          </div>
          <div class="flex min-w-0 flex-col gap-2">
            <h1 class="text-2xl font-semibold tracking-[-0.025em] sm:text-3xl">
              {{ props.screen.name }}
            </h1>
            <p v-if="props.screen.description" class="max-w-2xl text-sm leading-relaxed text-muted-foreground">
              {{ props.screen.description }}
            </p>
            <div class="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted-foreground">
              <span>
                Updated {{ props.screen.updated_relative }}
                <template v-if="props.screen.author_name">by {{ props.screen.author_name }}</template>
              </span>
              <template v-for="part in summary" :key="part">
                <span class="text-muted-foreground/60" aria-hidden="true">·</span>
                <span class="tabular-nums">{{ part }}</span>
              </template>
              <template v-if="props.screen.reference_count > 0">
                <span class="text-muted-foreground/60" aria-hidden="true">·</span>
                <Link
                  :href="props.screen.references_url"
                  class="inline-flex items-center gap-1 rounded-sm outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
                >
                  <Link2 class="size-3" aria-hidden="true" />
                  {{ props.screen.reference_count }}
                  {{ props.screen.reference_count === 1 ? 'reference' : 'references' }}
                </Link>
              </template>
            </div>
            <div v-if="props.screen.tags.length" class="flex flex-wrap gap-1.5 pt-1">
              <Link v-for="tag in props.screen.tags" :key="tag.label" :href="tag.url">
                <Badge variant="outline">{{ tag.label }}</Badge>
              </Link>
            </div>
          </div>
        </div>
      </header>

      <EmptyState
        v-if="props.screen.items.length === 0"
        :icon="BookOpen"
        title="This book is empty"
        description="Start by adding a page or organizing content into chapters."
      >
        <Button v-if="props.shell?.newUrl" size="sm" as-child>
          <Link :href="props.shell.newUrl">
            <Plus class="size-3.5" aria-hidden="true" />
            New page
          </Link>
        </Button>
        <Button
          v-if="props.screen.can_create_chapter && props.screen.create_chapter_url"
          variant="outline"
          size="sm"
          as-child
        >
          <Link :href="props.screen.create_chapter_url">New chapter</Link>
        </Button>
      </EmptyState>

      <Card v-else class="divide-y divide-border/70 overflow-hidden">
        <Link
          v-for="(item, idx) in props.screen.items"
          :key="`${item.url}-${idx}`"
          :href="item.url"
          class="group flex items-center justify-between gap-4 py-3 pr-3.5 pl-5 outline-none transition-colors hover:bg-muted/40 focus-visible:bg-muted/40 focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:ring-inset"
        >
          <div class="flex min-w-0 items-center gap-3">
            <FolderClosed
              v-if="item.kind === 'chapter'"
              class="size-4 shrink-0 text-chapter"
              aria-hidden="true"
            />
            <FileEdit
              v-else-if="item.kind_label === 'Draft'"
              class="size-4 shrink-0 text-warning"
              aria-hidden="true"
            />
            <FileText
              v-else
              class="size-4 shrink-0 text-muted-foreground transition-colors group-hover:text-page"
              aria-hidden="true"
            />
            <span class="truncate font-medium text-foreground">
              {{ item.name }}
            </span>
            <Badge v-if="item.kind !== 'chapter' && item.kind_label === 'Draft'" variant="warning" size="sm">
              Draft
            </Badge>
          </div>
          <div class="flex shrink-0 items-center gap-1.5 text-xs whitespace-nowrap text-muted-foreground tabular-nums">
            <span v-if="rowNote(item)">{{ rowNote(item) }}</span>
            <ChevronRight
              class="size-4 text-muted-foreground/50 transition-[color,translate] group-hover:translate-x-0.5 group-hover:text-foreground"
              aria-hidden="true"
            />
          </div>
        </Link>
      </Card>
    </div>
  </AppLayout>
</template>
