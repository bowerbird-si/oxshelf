<script setup lang="ts">
import { ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { ChevronLeft, ChevronRight, Search, Tag } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, EmptyState, Input, Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface TagRow {
  name: string;
  value?: string;
  usages?: number;
  values?: number;
  page_count?: number;
  book_count?: number;
  chapter_count?: number;
  shelf_count?: number;
}

const props = defineProps<{
  pageTitle?: string;
  tags: TagRow[];
  name?: string;
  search?: string;
  pagination?: { previous?: string | null; next?: string | null };
}>();

const search = ref(props.search ?? '');

function submit(): void {
  const qs = new URLSearchParams();
  if (props.name) qs.set('name', props.name);
  if (search.value.trim()) qs.set('search', search.value.trim());
  const q = qs.toString();
  router.visit(mountUrl(q ? `/tags?${q}` : '/tags'));
}

function searchTagUrl(tag: TagRow): string {
  const expr = tag.value ? `[${tag.name}=${tag.value}]` : `[${tag.name}]`;
  return mountUrl(`/search?term=${encodeURIComponent(expr)}`);
}
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Tags'" active-nav="tags">
    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
        <div>
          <div class="flex items-center gap-2">
            <Tag class="size-5 text-muted-foreground" aria-hidden="true" />
            <h1 class="text-2xl font-semibold tracking-[-0.025em]">
              {{ props.name ? `Tag: ${props.name}` : 'Tags' }}
            </h1>
          </div>
          <p class="mt-1 text-sm text-muted-foreground">
            Browse labels and metadata values applied across books, chapters, and pages.
          </p>
        </div>

        <form class="flex items-center gap-2" @submit.prevent="submit">
          <div class="relative w-56">
            <Search
              class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input v-model="search" type="search" placeholder="Filter tags…" class="h-8 pl-8 text-xs" />
          </div>
          <Button type="submit" variant="outline" size="sm">Filter</Button>
          <Button v-if="props.name" variant="ghost" size="sm" as-child>
            <Link :href="mountUrl('/tags')">All tags</Link>
          </Button>
        </form>
      </div>

      <EmptyState
        v-if="props.tags.length === 0"
        :icon="Tag"
        title="No tags found"
        description="Add tags to shelves, books, chapters, or pages to organize your workspace."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Tag</TableHead>
              <TableHead class="text-right">Usages</TableHead>
              <TableHead class="hidden sm:table-cell text-right">Values</TableHead>
              <TableHead class="w-28 text-right">Explore</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="(tag, idx) in props.tags" :key="`${tag.name}-${tag.value ?? idx}`">
              <TableCell>
                <div class="flex items-center gap-2">
                  <Link
                    :href="searchTagUrl(tag)"
                    class="font-medium text-foreground hover:text-primary hover:underline"
                  >
                    <Badge variant="secondary">{{ tag.value ? `${tag.name}: ${tag.value}` : tag.name }}</Badge>
                  </Link>
                </div>
              </TableCell>
              <TableCell class="text-right tabular-nums text-muted-foreground">
                {{ tag.usages ?? 0 }}
              </TableCell>
              <TableCell class="hidden sm:table-cell text-right tabular-nums text-muted-foreground">
                <Link
                  v-if="!props.name && (tag.values ?? 0) > 0"
                  :href="mountUrl(`/tags?name=${encodeURIComponent(tag.name)}`)"
                  class="text-link hover:underline"
                >
                  {{ tag.values }} values
                </Link>
                <span v-else>—</span>
              </TableCell>
              <TableCell class="text-right">
                <Button variant="ghost" size="xs" as-child>
                  <Link :href="searchTagUrl(tag)">View items</Link>
                </Button>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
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
