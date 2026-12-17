<script setup lang="ts">
import { computed } from 'vue';
import { Link } from '@inertiajs/vue3';
import { ArrowUpRight, BookOpen, FileText, FolderClosed, Library } from 'lucide-vue-next';
import type { Component } from 'vue';
import { mountUrl } from '@/lib/utils';
import type { Backlink } from './types';

/** Pages that link to this one. */
const props = defineProps<{
  backlinks: Backlink[];
  referenceCount?: number;
  referencesUrl?: string;
}>();

const ICONS: Record<string, { icon: Component; tone: string }> = {
  page: { icon: FileText, tone: 'text-page' },
  chapter: { icon: FolderClosed, tone: 'text-chapter' },
  book: { icon: BookOpen, tone: 'text-book' },
  shelf: { icon: Library, tone: 'text-shelf' },
  bookshelf: { icon: Library, tone: 'text-shelf' },
};

const total = computed(() => Math.max(props.referenceCount ?? 0, props.backlinks.length));
const hidden = computed(() => total.value - props.backlinks.length);
</script>

<template>
  <section v-if="props.backlinks.length" id="ox-reader-backlinks" aria-labelledby="ox-reader-backlinks-title">
    <div class="mb-3 flex items-baseline justify-between gap-3">
      <h2 id="ox-reader-backlinks-title" class="text-sm font-semibold text-foreground">
        Linked from
        <span class="ml-1 font-normal text-muted-foreground tabular-nums">{{ total }}</span>
      </h2>
      <Link
        v-if="props.referencesUrl && hidden > 0"
        :href="mountUrl(props.referencesUrl)"
        class="inline-flex items-center gap-1 rounded-sm text-[0.8125rem] font-medium text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40"
      >
        All references
        <ArrowUpRight class="size-3.5" aria-hidden="true" />
      </Link>
    </div>
    <ul class="grid gap-px overflow-hidden rounded-xl border bg-border sm:grid-cols-2">
      <li v-for="link in props.backlinks" :key="`${link.kind}-${link.id}`" class="bg-card">
        <Link
          :href="mountUrl(link.url)"
          class="group/backlink flex h-full items-center gap-2.5 px-3 py-2.5 outline-none transition-colors hover:bg-accent/60 focus-visible:bg-accent/60"
        >
          <component
            :is="(ICONS[link.kind] ?? ICONS.page).icon"
            :class="['size-4 shrink-0', (ICONS[link.kind] ?? ICONS.page).tone]"
            aria-hidden="true"
          />
          <span class="flex min-w-0 flex-1 flex-col">
            <span class="truncate text-[0.8125rem] font-medium text-foreground">{{ link.name }}</span>
            <span v-if="link.book_name" class="truncate text-xs text-muted-foreground">{{ link.book_name }}</span>
          </span>
        </Link>
      </li>
    </ul>
  </section>
</template>
