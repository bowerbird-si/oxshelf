<script setup lang="ts">
import { computed } from 'vue';
import { Link } from '@inertiajs/vue3';
import { ArrowLeft, FileText, Link2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, EmptyState } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface EntityTarget {
  id: number;
  name: string;
  url: string;
}

interface RefRow {
  from?: { id: number; name: string; type?: string; url: string; updated_at_relative?: string };
}

const props = defineProps<{
  pageTitle?: string;
  entityKind: 'shelf' | 'book' | 'chapter' | 'page';
  shelf?: EntityTarget;
  book?: EntityTarget;
  chapter?: EntityTarget;
  page?: EntityTarget;
  references: RefRow[];
}>();

const entity = computed(() => props.page ?? props.chapter ?? props.book ?? props.shelf);
</script>

<template>
  <AppLayout :title="props.pageTitle || 'References'">
    <div v-if="entity" class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <div class="flex items-center gap-2">
            <Link2 class="size-5 text-primary" aria-hidden="true" />
            <h1 class="text-2xl font-semibold tracking-[-0.025em]">Incoming references</h1>
          </div>
          <p class="mt-1 text-sm text-muted-foreground">Items linking to “{{ entity.name }}”.</p>
        </div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl(entity.url)">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            Back
          </Link>
        </Button>
      </div>

      <EmptyState
        v-if="!props.references.length"
        :icon="Link2"
        title="No incoming references"
        description="No other visible pages or books currently link here."
      />

      <Card v-else class="divide-y divide-border/70">
        <Link
          v-for="(row, idx) in props.references"
          :key="idx"
          :href="mountUrl(row.from?.url || '/')"
          class="group flex items-center justify-between gap-4 px-5 py-3.5 transition-colors hover:bg-muted/35"
        >
          <div class="flex min-w-0 items-center gap-3">
            <FileText class="size-4 shrink-0 text-muted-foreground group-hover:text-primary" aria-hidden="true" />
            <span class="truncate font-medium text-foreground group-hover:text-primary">
              {{ row.from?.name || 'Referenced item' }}
            </span>
            <Badge v-if="row.from?.type" variant="outline" size="sm" class="capitalize">
              {{ row.from.type }}
            </Badge>
          </div>
          <span v-if="row.from?.updated_at_relative" class="shrink-0 text-xs text-muted-foreground">
            {{ row.from.updated_at_relative }}
          </span>
        </Link>
      </Card>
    </div>
  </AppLayout>
</template>
