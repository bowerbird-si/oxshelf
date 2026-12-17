<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { Copy, RefreshCw, Sparkles } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Select,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface DuplicatePair {
  left_id: number;
  left_name: string;
  left_book: string;
  left_url: string;
  right_id: number;
  right_name: string;
  right_book: string;
  right_url: string;
  similarity_pct: string;
}

const props = defineProps<{
  pageTitle?: string;
  enabled: boolean;
  provider_label?: string;
  model?: string;
  books?: Array<{ id: string | number; name: string }>;
  thresholds?: Array<{ value: string; label: string }>;
  selected_book?: string;
  threshold?: string;
  pairs: DuplicatePair[];
  indexed_pages?: number;
  total_visible_pages?: number;
}>();

const selectedBook = ref(props.selected_book || '__all__');
const threshold = ref(props.threshold || '0.85');
const reindexing = ref(false);

const bookOptions = computed(() => [
  { value: '__all__', label: 'All books' },
  ...(props.books ?? []).map((b) => ({ value: String(b.id), label: b.name })),
]);

const thresholdOptions = computed(() =>
  (props.thresholds ?? [
    { value: '0.75', label: '75%' },
    { value: '0.80', label: '80%' },
    { value: '0.85', label: '85%' },
    { value: '0.90', label: '90%' },
    { value: '0.95', label: '95%' },
  ]).map((t) => ({ value: t.value, label: `≥ ${t.label} similar` })),
);

function applyFilter(): void {
  const qs = new URLSearchParams();
  if (selectedBook.value !== '__all__') qs.set('book', selectedBook.value);
  qs.set('threshold', threshold.value);
  router.visit(mountUrl(`/settings/duplicates?${qs.toString()}`));
}

function queueReindex(): void {
  reindexing.value = true;
  router.post(
    mountUrl('/settings/duplicates/reindex'),
    {},
    {
      onFinish: () => {
        reindexing.value = false;
      },
    },
  );
}
</script>

<template>
  <SettingsLayout
    active="duplicates"
    :title="props.pageTitle || 'Near-duplicate pages'"
    description="Detect semantically overlapping pages using vector embeddings."
    wide
  >
    <template #actions>
      <Button v-if="props.enabled" variant="outline" size="sm" :loading="reindexing" @click="queueReindex">
        <RefreshCw class="size-3.5" aria-hidden="true" />
        Queue reindex
      </Button>
    </template>

    <EmptyState
      v-if="!props.enabled"
      :icon="Sparkles"
      title="Semantic embeddings are disabled"
      description="Configure EMBEDDINGS_PROVIDER in your .env file to enable hybrid search and near-duplicate detection."
    />

    <div v-else class="flex flex-col gap-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
          <Badge variant="secondary">{{ props.provider_label }} · {{ props.model }}</Badge>
          <span>{{ props.indexed_pages ?? 0 }} / {{ props.total_visible_pages ?? 0 }} visible pages indexed</span>
        </div>

        <div class="flex items-center gap-2">
          <Select v-model="selectedBook" :options="bookOptions" size="sm" class="w-44" @update:model-value="applyFilter" />
          <Select v-model="threshold" :options="thresholdOptions" size="sm" class="w-36" @update:model-value="applyFilter" />
        </div>
      </div>

      <EmptyState
        v-if="!props.pairs.length"
        :icon="Copy"
        title="No near-duplicate pages detected"
        description="No visible page pairs exceeded the selected similarity threshold."
      />

      <Card v-else class="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Page A</TableHead>
              <TableHead>Page B</TableHead>
              <TableHead class="text-right">Similarity</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="pair in props.pairs" :key="`${pair.left_id}-${pair.right_id}`">
              <TableCell>
                <Link :href="mountUrl(pair.left_url)" class="font-medium text-link hover:underline">
                  {{ pair.left_name }}
                </Link>
                <div class="text-xs text-muted-foreground">{{ pair.left_book }}</div>
              </TableCell>
              <TableCell>
                <Link :href="mountUrl(pair.right_url)" class="font-medium text-link hover:underline">
                  {{ pair.right_name }}
                </Link>
                <div class="text-xs text-muted-foreground">{{ pair.right_book }}</div>
              </TableCell>
              <TableCell class="text-right">
                <Badge variant="warning" size="sm" class="font-mono">{{ pair.similarity_pct }}</Badge>
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </Card>
    </div>
  </SettingsLayout>
</template>
