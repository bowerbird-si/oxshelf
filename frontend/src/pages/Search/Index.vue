<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import {
  BookOpen,
  ChevronLeft,
  ChevronRight,
  FileText,
  FolderClosed,
  FolderOpen,
  Search,
} from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, EmptyState, Input } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface SearchEntity {
  id: number;
  type: string;
  name: string;
  preview_name?: string;
  matched_excerpt?: string;
  excerpt?: string;
  url: string;
  book?: { name: string } | null;
  chapter?: { name: string } | null;
  tags?: Array<{ name: string; value?: string }>;
  updated_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  entities: SearchEntity[];
  total: number;
  term: string;
  pagination?: {
    previous?: string | null;
    next?: string | null;
  };
}>();

const searchInput = ref(props.term ?? '');
const validKinds = new Set(['page', 'chapter', 'book', 'bookshelf']);
const initialTypes =
  typeof window !== 'undefined'
    ? new URLSearchParams(window.location.search)
        .getAll('types[]')
        .filter((t) => validKinds.has(t))
    : [];
const activeTypes = ref<string[]>(initialTypes);

interface ExcerptSegment {
  text: string;
  bold: boolean;
}

function parseExcerptSegments(raw?: string): ExcerptSegment[] {
  if (!raw) return [];
  const doc = new DOMParser().parseFromString(raw, 'text/html');
  const out: ExcerptSegment[] = [];
  const walk = (node: Node, bold: boolean): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      const text = node.textContent ?? '';
      if (text) out.push({ text, bold });
      return;
    }
    if (node.nodeType === Node.ELEMENT_NODE) {
      const el = node as Element;
      const nextBold = bold || el.tagName === 'STRONG' || el.tagName === 'B' || el.tagName === 'MARK';
      for (const child of el.childNodes) walk(child, nextBold);
    }
  };
  for (const child of doc.body.childNodes) walk(child, false);
  return out;
}

function submitSearch(): void {
  const params = new URLSearchParams();
  if (searchInput.value.trim()) params.set('term', searchInput.value.trim());
  for (const t of activeTypes.value) params.append('types[]', t);
  const qs = params.toString();
  router.visit(mountUrl(qs ? `/search?${qs}` : '/search'));
}

function toggleType(kind: string): void {
  if (activeTypes.value.includes(kind)) {
    activeTypes.value = activeTypes.value.filter((k) => k !== kind);
  } else {
    activeTypes.value = [...activeTypes.value, kind];
  }
  submitSearch();
}

const kindOptions = [
  { key: 'page', label: 'Pages' },
  { key: 'chapter', label: 'Chapters' },
  { key: 'book', label: 'Books' },
  { key: 'bookshelf', label: 'Shelves' },
];
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Search'">
    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <div class="flex flex-col gap-1">
        <h1 class="text-2xl font-semibold tracking-[-0.025em]">Search</h1>
        <p class="text-sm text-muted-foreground">
          Full-text, tag (`[tag=val]`), exact (`"phrase"`), and hybrid semantic search across your workspace.
        </p>
      </div>

      <form class="flex flex-col gap-3" @submit.prevent="submitSearch">
        <div class="flex gap-2">
          <div class="relative flex-1">
            <Search
              class="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              v-model="searchInput"
              type="search"
              placeholder='Search pages, books, [tags], or "exact phrases"…'
              class="pl-9"
              autofocus
            />
          </div>
          <Button type="submit">Search</Button>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <span class="mr-1 text-xs text-muted-foreground">Filter:</span>
          <Button
            v-for="opt in kindOptions"
            :key="opt.key"
            type="button"
            size="xs"
            :variant="activeTypes.includes(opt.key) ? 'default' : 'outline'"
            @click="toggleType(opt.key)"
          >
            {{ opt.label }}
          </Button>
        </div>
      </form>

      <div v-if="props.term" class="text-xs text-muted-foreground">
        Showing {{ props.entities.length }} of {{ props.total }} result{{ props.total === 1 ? '' : 's' }}
        for <span class="font-medium text-foreground">“{{ props.term }}”</span>
      </div>

      <EmptyState
        v-if="props.entities.length === 0"
        :icon="Search"
        :title="props.term ? 'No results found' : 'Enter a search term'"
        :description="
          props.term
            ? 'Try different keywords, fewer filters, or search by tag.'
            : 'Type keywords above to search across visible books, chapters, and pages.'
        "
      />

      <Card v-else class="divide-y divide-border/70">
        <Link
          v-for="item in props.entities"
          :key="`${item.type}-${item.id}`"
          :href="mountUrl(item.url)"
          class="group flex flex-col gap-1.5 px-5 py-4 transition-colors hover:bg-muted/35"
        >
          <div class="flex items-center justify-between gap-3">
            <div class="flex min-w-0 items-center gap-2.5">
              <FolderOpen v-if="item.type === 'bookshelf'" class="size-4 shrink-0 text-primary" aria-hidden="true" />
              <BookOpen v-else-if="item.type === 'book'" class="size-4 shrink-0 text-primary" aria-hidden="true" />
              <FolderClosed v-else-if="item.type === 'chapter'" class="size-4 shrink-0 text-primary" aria-hidden="true" />
              <FileText v-else class="size-4 shrink-0 text-muted-foreground group-hover:text-primary" aria-hidden="true" />
              <span class="truncate font-medium text-foreground group-hover:text-primary">
                {{ item.name }}
              </span>
              <Badge variant="outline" size="sm" class="capitalize">{{ item.type === 'bookshelf' ? 'shelf' : item.type }}</Badge>
            </div>
            <span v-if="item.updated_at_relative" class="shrink-0 text-xs text-muted-foreground">
              {{ item.updated_at_relative }}
            </span>
          </div>

          <div v-if="item.book?.name || item.chapter?.name" class="pl-6.5 text-xs text-muted-foreground">
            <span v-if="item.book?.name">{{ item.book.name }}</span>
            <span v-if="item.book?.name && item.chapter?.name"> / </span>
            <span v-if="item.chapter?.name">{{ item.chapter.name }}</span>
          </div>

          <p
            v-if="item.matched_excerpt || item.excerpt"
            class="line-clamp-2 pl-6.5 text-xs leading-relaxed text-muted-foreground"
          >
            <template
              v-for="(seg, idx) in parseExcerptSegments(item.matched_excerpt || item.excerpt)"
              :key="idx"
            >
              <strong v-if="seg.bold" class="font-semibold text-foreground">{{ seg.text }}</strong>
              <template v-else>{{ seg.text }}</template>
            </template>
          </p>

          <div v-if="item.tags?.length" class="flex flex-wrap gap-1 pt-1 pl-6.5">
            <Badge v-for="t in item.tags.slice(0, 5)" :key="`${t.name}-${t.value}`" variant="secondary" size="sm">
              {{ t.value ? `${t.name}: ${t.value}` : t.name }}
            </Badge>
          </div>
        </Link>
      </Card>

      <div v-if="props.pagination?.previous || props.pagination?.next" class="flex items-center justify-between">
        <Button v-if="props.pagination?.previous" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.pagination.previous)">
            <ChevronLeft class="size-4" aria-hidden="true" />
            Previous
          </Link>
        </Button>
        <div v-else />
        <Button v-if="props.pagination?.next" variant="outline" size="sm" as-child>
          <Link :href="mountUrl(props.pagination.next)">
            Next
            <ChevronRight class="size-4" aria-hidden="true" />
          </Link>
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
