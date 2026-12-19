<script setup lang="ts">
import { ref } from 'vue';
import { Link } from '@inertiajs/vue3';
import {
  Copy,
  Download,
  FileText,
  FolderClosed,
  FolderInput,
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
import { apiJson } from '@/lib/utils';

interface ChapterPageItem {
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
    author_name: string;
    updated_relative: string;
    tags: Array<{ name: string; value: string; label: string; url: string }>;
    reference_count: number;
    references_url: string;
    is_favourite?: boolean;
    mirror?: { path: string; url?: string | null } | null;
    can_create_page?: boolean;
    create_page_url?: string;
    can_edit?: boolean;
    edit_url?: string;
    can_copy?: boolean;
    copy_url?: string;
    can_move?: boolean;
    move_url?: string;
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
    pages: ChapterPageItem[];
  };
}>();

const { isGuest } = useAuth();
const toast = useToast();
const isFavourite = ref(Boolean(props.screen.is_favourite));
const favBusy = ref(false);

async function toggleFavourite(): Promise<void> {
  if (isGuest.value || favBusy.value) return;
  favBusy.value = true;
  try {
    const res = await apiJson<{ active: boolean }>('/ajax/ui/favourites/toggle', {
      method: 'POST',
      body: { type: 'chapter', id: props.screen.id },
    });
    isFavourite.value = res.active;
    toast.success(res.active ? 'Added chapter to favourites' : 'Removed chapter from favourites');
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

      <Button v-if="props.shell?.newUrl" size="sm" as-child>
        <Link :href="props.shell.newUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          New page
        </Link>
      </Button>

      <DropdownMenu>
        <DropdownMenuTrigger as-child>
          <Button variant="outline" size="icon-sm" aria-label="Chapter actions">
            <MoreHorizontal class="size-4" aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem v-if="props.screen.can_edit && props.screen.edit_url" as-child>
            <Link :href="props.screen.edit_url">
              <Pencil class="size-3.5" aria-hidden="true" />
              Edit chapter
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_copy && props.screen.copy_url" as-child>
            <Link :href="props.screen.copy_url">
              <Copy class="size-3.5" aria-hidden="true" />
              Copy chapter
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_move && props.screen.move_url" as-child>
            <Link :href="props.screen.move_url">
              <FolderInput class="size-3.5" aria-hidden="true" />
              Move chapter
            </Link>
          </DropdownMenuItem>
          <DropdownMenuItem v-if="props.screen.can_permissions && props.screen.permissions_url" as-child>
            <Link :href="props.screen.permissions_url">
              <Shield class="size-3.5" aria-hidden="true" />
              Permissions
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
                Delete chapter
              </Link>
            </DropdownMenuItem>
          </template>
        </DropdownMenuContent>
      </DropdownMenu>
    </template>

    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <header class="flex flex-col gap-2 border-b pb-6">
        <div class="flex items-center gap-2 text-xs font-medium text-primary">
          <FolderClosed class="size-3.5" aria-hidden="true" />
          Chapter
        </div>
        <h1 class="text-2xl font-semibold tracking-[-0.025em] sm:text-3xl">
          {{ props.screen.name }}
        </h1>
        <p v-if="props.screen.mirror" class="text-sm text-muted-foreground">
          Mirrored from <code>{{ props.screen.mirror.path }}</code>
        </p>
        <p v-if="props.screen.description" class="max-w-2xl text-sm leading-relaxed text-muted-foreground">
          {{ props.screen.description }}
        </p>
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
          <span v-if="props.screen.author_name">Updated by {{ props.screen.author_name }}</span>
          <span>{{ props.screen.updated_relative }}</span>
          <span>· {{ props.screen.pages.length }} {{ props.screen.pages.length === 1 ? 'page' : 'pages' }}</span>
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
      </header>

      <EmptyState
        v-if="props.screen.pages.length === 0"
        :icon="FileText"
        title="No pages in this chapter"
        description="Add the first page to this chapter."
      >
        <Button v-if="props.shell?.newUrl" size="sm" as-child>
          <Link :href="props.shell.newUrl">
            <Plus class="size-3.5" aria-hidden="true" />
            New page
          </Link>
        </Button>
      </EmptyState>

      <Card v-else class="divide-y divide-border/70">
        <Link
          v-for="(page, idx) in props.screen.pages"
          :key="`${page.url}-${idx}`"
          :href="page.url"
          class="group flex items-center justify-between gap-4 px-5 py-3.5 transition-colors hover:bg-muted/35"
        >
          <div class="flex min-w-0 items-center gap-3">
            <FileText
              class="size-4 shrink-0 text-muted-foreground group-hover:text-primary"
              aria-hidden="true"
            />
            <span class="truncate font-medium text-foreground group-hover:text-primary">
              {{ page.name }}
            </span>
          </div>
          <span class="shrink-0 text-xs text-muted-foreground whitespace-nowrap">
            {{ page.updated_relative }}
          </span>
        </Link>
      </Card>
    </div>
  </AppLayout>
</template>
