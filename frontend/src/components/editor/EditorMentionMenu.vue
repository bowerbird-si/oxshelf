<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, watch } from 'vue';
import type { Editor } from '@tiptap/core';
import { Avatar } from '@/components/ui';
import { cn } from '@/lib/utils';
import { editorRequest, EDITOR_CHROME_HEIGHT, rangeRect, useFloating, type TextRange } from './editorKit';

interface MentionRow {
  id: number;
  name: string;
}

const props = defineProps<{
  editor: Editor;
  query: string;
  range: TextRange;
}>();

const emit = defineEmits<{ close: [] }>();

const root = ref<HTMLElement | null>(null);
const list = ref<HTMLElement | null>(null);
const rows = ref<MentionRow[]>([]);
const loading = ref(true);
const active = ref(0);

const floating = useFloating(root, () => rangeRect(props.editor, props.range.from), {
  side: 'bottom',
  align: 'start',
  gap: 6,
  minTop: EDITOR_CHROME_HEIGHT,
});

let timer: ReturnType<typeof setTimeout> | undefined;
let request: AbortController | null = null;

watch(
  () => props.query,
  (query) => {
    clearTimeout(timer);
    request?.abort();
    loading.value = true;
    timer = setTimeout(async () => {
      const controller = new AbortController();
      request = controller;
      try {
        const result = await editorRequest<{ items?: unknown }>(
          `/ajax/editor/mentions?q=${encodeURIComponent(query)}`,
          { signal: controller.signal },
        );
        if (controller.signal.aborted) return;
        rows.value = (Array.isArray(result.items) ? result.items : []).filter(
          (row): row is MentionRow =>
            Boolean(row) && Number.isInteger(row.id) && row.id >= 0 && typeof row.name === 'string',
        );
      } catch {
        // Suggestions are optional: a failed lookup never interrupts writing.
        if (controller.signal.aborted) return;
        rows.value = [];
      }
      active.value = 0;
      loading.value = false;
      void nextTick(floating.update);
    }, 140);
  },
  { immediate: true },
);

watch(
  () => props.range.from,
  () => void nextTick(floating.update),
);
watch(active, () => {
  void nextTick(() => {
    list.value?.querySelector<HTMLElement>('[data-active="true"]')?.scrollIntoView({ block: 'nearest' });
  });
});

onBeforeUnmount(() => {
  clearTimeout(timer);
  request?.abort();
});

function choose(row: MentionRow | undefined): void {
  if (!row) return;
  emit('close');
  props.editor
    .chain()
    .focus()
    .deleteRange({ from: props.range.from, to: props.range.to })
    .insertContent([
      { type: 'mention', attrs: { userId: row.id, label: row.name } },
      { type: 'text', text: ' ' },
    ])
    .run();
}

function onKeyDown(event: KeyboardEvent): boolean {
  if (event.key === 'Escape') {
    emit('close');
    return true;
  }
  const count = rows.value.length;
  if (count === 0) return false;
  if (event.key === 'ArrowDown') {
    active.value = (active.value + 1) % count;
    return true;
  }
  if (event.key === 'ArrowUp') {
    active.value = (active.value - 1 + count) % count;
    return true;
  }
  if (event.key === 'Enter' || event.key === 'Tab') {
    choose(rows.value[active.value]);
    return true;
  }
  return false;
}

defineExpose({ onKeyDown });
</script>

<template>
  <Teleport to="body">
    <div
      ref="root"
      :style="floating.style.value"
      :class="
        cn(
          'fixed z-40 flex max-h-72 w-64 flex-col overflow-hidden rounded-lg bg-popover text-popover-foreground shadow-overlay transition-opacity duration-100',
          floating.placed.value ? 'opacity-100' : 'opacity-0',
        )
      "
      @mousedown.prevent
    >
      <div class="px-3 pt-2 pb-1 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase">
        Mention someone
      </div>
      <div
        v-if="rows.length"
        ref="list"
        role="listbox"
        aria-label="People"
        class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-1 pb-1"
      >
        <button
          v-for="(row, index) in rows"
          :key="row.id"
          type="button"
          role="option"
          :aria-selected="index === active"
          :data-active="index === active"
          class="flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left outline-none data-[active=true]:bg-accent"
          @mousemove="active = index"
          @click="choose(row)"
        >
          <Avatar :name="row.name" :hue="row.id" size="sm" />
          <span class="truncate text-[0.8125rem] font-medium text-foreground">{{ row.name }}</span>
        </button>
      </div>
      <div v-else class="px-3 pt-1 pb-3 text-[0.8125rem] text-muted-foreground">
        {{ loading ? 'Searching…' : props.query ? `No one matches “${props.query}”.` : 'Type a name.' }}
      </div>
    </div>
  </Teleport>
</template>
