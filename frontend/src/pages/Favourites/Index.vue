<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { BookOpen, FileText, FolderClosed, FolderOpen, Star } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, EmptyState } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface FavEntity {
  id: number;
  type: string;
  name: string;
  excerpt?: string;
  url: string;
  updated_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  title?: string;
  entities: FavEntity[];
  has_more_link?: string | null;
}>();
</script>

<template>
  <AppLayout :title="props.pageTitle || props.title || 'Favourites'" active-nav="favourites">
    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <div class="flex flex-col gap-1">
        <div class="flex items-center gap-2">
          <Star class="size-5 text-warning" aria-hidden="true" />
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">
            {{ props.title || 'My Favourites' }}
          </h1>
        </div>
        <p class="text-sm text-muted-foreground">
          Starred shelves, books, chapters, and pages for fast access.
        </p>
      </div>

      <EmptyState
        v-if="props.entities.length === 0"
        :icon="Star"
        title="No favourites yet"
        description="Star any page, chapter, book, or shelf to pin it here."
      >
        <Button variant="outline" size="sm" as-child>
          <Link :href="mountUrl('/books')">Browse Library</Link>
        </Button>
      </EmptyState>

      <Card v-else class="divide-y divide-border/70">
        <Link
          v-for="item in props.entities"
          :key="`${item.type}-${item.id}`"
          :href="mountUrl(item.url)"
          class="group flex items-start justify-between gap-4 px-5 py-4 transition-colors hover:bg-muted/35"
        >
          <div class="flex min-w-0 items-start gap-3">
            <FolderOpen v-if="item.type === 'bookshelf'" class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
            <BookOpen v-else-if="item.type === 'book'" class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
            <FolderClosed v-else-if="item.type === 'chapter'" class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
            <FileText v-else class="mt-0.5 size-4 shrink-0 text-muted-foreground group-hover:text-primary" aria-hidden="true" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <span class="truncate font-medium text-foreground group-hover:text-primary">{{ item.name }}</span>
                <Badge variant="outline" size="sm" class="capitalize">{{ item.type === 'bookshelf' ? 'shelf' : item.type }}</Badge>
              </div>
              <p v-if="item.excerpt" class="mt-0.5 line-clamp-2 text-xs text-muted-foreground">
                {{ item.excerpt }}
              </p>
            </div>
          </div>
          <span v-if="item.updated_at_relative" class="shrink-0 text-xs text-muted-foreground whitespace-nowrap">
            {{ item.updated_at_relative }}
          </span>
        </Link>
      </Card>

      <div v-if="props.has_more_link" class="flex justify-center">
        <Button variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.has_more_link)">Load more</Link>
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
