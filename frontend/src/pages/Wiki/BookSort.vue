<script setup lang="ts">
import { ref } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { ArrowDown, ArrowLeft, ArrowUp, FileText, FolderClosed, Save } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle } from '@/components/ui';
import { invalidateNavBook } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';

interface SortChild {
  id: number;
  type: 'chapter' | 'page';
  name: string;
  pages?: Array<{ id: number; name: string }>;
}

const props = defineProps<{
  pageTitle?: string;
  book: { id: number; name: string; url: string };
  book_children: SortChild[];
}>();

const items = ref<SortChild[]>(
  props.book_children.map((item) => ({
    ...item,
    pages: item.pages ? [...item.pages] : [],
  })),
);

const form = useForm({ 'sort-tree': '' });

function moveTop(idx: number, delta: -1 | 1): void {
  const next = idx + delta;
  if (next < 0 || next >= items.value.length) return;
  const copy = [...items.value];
  const [moved] = copy.splice(idx, 1);
  copy.splice(next, 0, moved);
  items.value = copy;
}

function moveChapterPage(chIdx: number, pIdx: number, delta: -1 | 1): void {
  const ch = items.value[chIdx];
  if (!ch?.pages) return;
  const next = pIdx + delta;
  if (next < 0 || next >= ch.pages.length) return;
  const copy = [...ch.pages];
  const [moved] = copy.splice(pIdx, 1);
  copy.splice(next, 0, moved);
  ch.pages = copy;
}

function saveSort(): void {
  const map: Array<{ id: number; sort: number; parentChapter: number; type: string; book: number }> = [];
  items.value.forEach((item, idx) => {
    map.push({
      id: item.id,
      sort: idx,
      parentChapter: 0,
      type: item.type,
      book: props.book.id,
    });
    if (item.type === 'chapter' && item.pages?.length) {
      item.pages.forEach((p, pIdx) => {
        map.push({
          id: p.id,
          sort: pIdx,
          parentChapter: item.id,
          type: 'page',
          book: props.book.id,
        });
      });
    }
  });
  form['sort-tree'] = JSON.stringify(map);
  form.put(mountUrl(`${props.book.url}/sort`), {
    onSuccess: () => invalidateNavBook(props.book.id),
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Sort ${props.book.name}`">
    <div class="mx-auto flex w-full max-w-3xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">Sort {{ props.book.name }}</h1>
          <p class="mt-1 text-sm text-muted-foreground">
            Reorder chapters and pages inside this book.
          </p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(props.book.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back to book
          </Link>
        </Button>
      </div>

      <Card>
        <CardHeader><CardTitle class="text-base">Book outline</CardTitle></CardHeader>
        <CardContent class="divide-y p-0">
          <div v-for="(item, idx) in items" :key="`${item.type}-${item.id}`" class="flex flex-col">
            <div class="flex items-center justify-between gap-3 px-4 py-3">
              <div class="flex min-w-0 items-center gap-2.5">
                <FolderClosed v-if="item.type === 'chapter'" class="size-4 text-primary" aria-hidden="true" />
                <FileText v-else class="size-4 text-muted-foreground" aria-hidden="true" />
                <span class="truncate text-sm font-medium">{{ item.name }}</span>
                <Badge variant="outline" size="sm" class="capitalize">{{ item.type }}</Badge>
              </div>
              <div class="flex items-center gap-1">
                <Button variant="ghost" size="icon-xs" :disabled="idx === 0" aria-label="Move up" @click="moveTop(idx, -1)">
                  <ArrowUp class="size-3.5" aria-hidden="true" />
                </Button>
                <Button variant="ghost" size="icon-xs" :disabled="idx === items.length - 1" aria-label="Move down" @click="moveTop(idx, 1)">
                  <ArrowDown class="size-3.5" aria-hidden="true" />
                </Button>
              </div>
            </div>

            <div v-if="item.type === 'chapter' && item.pages?.length" class="border-t bg-muted/20 pl-8">
              <div
                v-for="(page, pIdx) in item.pages"
                :key="page.id"
                class="flex items-center justify-between gap-3 border-b last:border-b-0 px-4 py-2 text-xs"
              >
                <div class="flex min-w-0 items-center gap-2">
                  <FileText class="size-3.5 text-muted-foreground" aria-hidden="true" />
                  <span class="truncate">{{ page.name }}</span>
                </div>
                <div class="flex items-center gap-1">
                  <Button variant="ghost" size="icon-xs" :disabled="pIdx === 0" aria-label="Move page up" @click="moveChapterPage(idx, pIdx, -1)">
                    <ArrowUp class="size-3" aria-hidden="true" />
                  </Button>
                  <Button variant="ghost" size="icon-xs" :disabled="pIdx === item.pages.length - 1" aria-label="Move page down" @click="moveChapterPage(idx, pIdx, 1)">
                    <ArrowDown class="size-3" aria-hidden="true" />
                  </Button>
                </div>
              </div>
            </div>
          </div>
        </CardContent>
      </Card>

      <div class="flex items-center justify-end gap-2">
        <Button variant="outline" as-child>
          <Link :href="mountUrl(props.book.url)">Cancel</Link>
        </Button>
        <Button :loading="form.processing" @click="saveSort">
          <Save class="size-4" aria-hidden="true" />
          Save order
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
