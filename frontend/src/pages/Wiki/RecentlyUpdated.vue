<script setup lang="ts">
import { computed } from 'vue';
import { Link } from '@inertiajs/vue3';
import { ChevronLeft, ChevronRight, Clock, FileText } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, EmptyState } from '@/components/ui';

interface RecentPage {
  name: string;
  excerpt?: string;
  url: string;
  updated_relative?: string;
  updated_at_relative?: string;
}

const props = defineProps<{
  pageTitle?: string;
  screen?: {
    pages: RecentPage[];
    page: number;
    has_pagination: boolean;
    prev_url: string;
    next_url: string;
  };
  entities?: RecentPage[];
  entities_pagination?: { previous?: string; next?: string };
}>();

const items = computed(() => props.screen?.pages ?? props.entities ?? []);
const prevUrl = computed(() => props.screen?.prev_url || props.entities_pagination?.previous || '');
const nextUrl = computed(() => props.screen?.next_url || props.entities_pagination?.next || '');
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Recently Updated Pages'" active-nav="recent">
    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-1">
        <div class="flex items-center gap-2">
          <Clock class="size-5 text-muted-foreground" aria-hidden="true" />
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">Recently updated</h1>
        </div>
        <p class="text-sm text-muted-foreground">
          Latest edits across all books you have access to.
        </p>
      </div>

      <EmptyState
        v-if="items.length === 0"
        :icon="FileText"
        title="No recently updated pages"
        description="Once pages are published or edited, they will appear here."
      />

      <Card v-else class="divide-y divide-border/70">
        <Link
          v-for="(item, idx) in items"
          :key="`${item.url}-${idx}`"
          :href="item.url"
          class="group flex items-start justify-between gap-4 px-5 py-4 transition-colors hover:bg-muted/35"
        >
          <div class="flex min-w-0 items-start gap-3">
            <FileText
              class="mt-0.5 size-4 shrink-0 text-muted-foreground group-hover:text-primary"
              aria-hidden="true"
            />
            <div class="min-w-0">
              <div class="font-medium text-foreground group-hover:text-primary">
                {{ item.name }}
              </div>
              <p v-if="item.excerpt" class="mt-0.5 line-clamp-2 text-xs leading-relaxed text-muted-foreground">
                {{ item.excerpt }}
              </p>
            </div>
          </div>
          <span class="shrink-0 text-xs text-muted-foreground whitespace-nowrap">
            {{ item.updated_relative || item.updated_at_relative || 'recently' }}
          </span>
        </Link>
      </Card>

      <div v-if="prevUrl || nextUrl" class="flex items-center justify-between pt-2">
        <Button v-if="prevUrl" variant="outline" size="sm" as-child>
          <Link :href="prevUrl">
            <ChevronLeft class="size-4" aria-hidden="true" />
            Previous
          </Link>
        </Button>
        <div v-else />
        <Button v-if="nextUrl" variant="outline" size="sm" as-child>
          <Link :href="nextUrl">
            Next
            <ChevronRight class="size-4" aria-hidden="true" />
          </Link>
        </Button>
      </div>
    </div>
  </AppLayout>
</template>
