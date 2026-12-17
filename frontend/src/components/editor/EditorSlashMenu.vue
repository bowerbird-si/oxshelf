<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import type { Editor } from '@tiptap/core';
import { cn } from '@/lib/utils';
import {
  availableCommands,
  COMMAND_GROUPS,
  EDITOR_CHROME_HEIGHT,
  filterCommands,
  rangeRect,
  useFloating,
  type BlockCommand,
  type EditorHost,
  type TextRange,
} from './editorKit';

const props = defineProps<{
  editor: Editor;
  host: EditorHost;
  query: string;
  range: TextRange;
}>();

const emit = defineEmits<{ close: [] }>();

const root = ref<HTMLElement | null>(null);
const list = ref<HTMLElement | null>(null);
const active = ref(0);

const matches = computed(() => filterCommands(availableCommands(props.host), props.query));

/** Grouped while browsing; a flat ranked list while filtering. */
const sections = computed(() => {
  if (props.query.trim()) return [{ label: '', items: matches.value }];
  return COMMAND_GROUPS.map((group) => ({
    label: group,
    items: matches.value.filter((command) => command.group === group),
  })).filter((section) => section.items.length > 0);
});
const flat = computed(() => sections.value.flatMap((section) => section.items));

const floating = useFloating(root, () => rangeRect(props.editor, props.range.from), {
  side: 'bottom',
  align: 'start',
  gap: 6,
  minTop: EDITOR_CHROME_HEIGHT,
});

watch(
  () => [props.query, props.range.from, flat.value.length],
  () => {
    active.value = 0;
    void nextTick(floating.update);
  },
  { immediate: true },
);

watch(active, () => {
  void nextTick(() => {
    list.value?.querySelector<HTMLElement>('[data-active="true"]')?.scrollIntoView({ block: 'nearest' });
  });
});

function choose(command: BlockCommand | undefined): void {
  if (!command) return;
  emit('close');
  command.run(props.editor, { from: props.range.from, to: props.range.to }, props.host);
}

/** Called by the editor's key handler while the menu is open. */
function onKeyDown(event: KeyboardEvent): boolean {
  const count = flat.value.length;
  if (event.key === 'Escape') {
    emit('close');
    return true;
  }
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
    choose(flat.value[active.value]);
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
          'fixed z-40 flex max-h-80 w-72 flex-col overflow-hidden rounded-lg bg-popover text-popover-foreground shadow-overlay transition-opacity duration-100',
          floating.placed.value ? 'opacity-100' : 'opacity-0',
        )
      "
      @mousedown.prevent
    >
      <div
        v-if="flat.length"
        ref="list"
        role="listbox"
        aria-label="Blocks"
        class="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1"
      >
        <template v-for="section in sections" :key="section.label || 'results'">
          <div
            v-if="section.label"
            class="px-2 pt-2 pb-1 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase first:pt-1.5"
          >
            {{ section.label }}
          </div>
          <button
            v-for="command in section.items"
            :key="command.id"
            type="button"
            role="option"
            :aria-selected="flat[active]?.id === command.id"
            :data-active="flat[active]?.id === command.id"
            class="flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left outline-none data-[active=true]:bg-accent"
            @mousemove="active = flat.indexOf(command)"
            @click="choose(command)"
          >
            <span
              class="flex size-8 shrink-0 items-center justify-center rounded-md border bg-card text-muted-foreground"
            >
              <component :is="command.icon" class="size-4" :stroke-width="1.75" aria-hidden="true" />
            </span>
            <span class="flex min-w-0 flex-1 flex-col">
              <span class="truncate text-[0.8125rem] leading-5 font-medium text-foreground">{{ command.label }}</span>
              <span class="truncate text-xs leading-4 text-muted-foreground">{{ command.description }}</span>
            </span>
            <span v-if="command.hint" class="shrink-0 font-mono text-[0.6875rem] text-muted-foreground/70">
              {{ command.hint }}
            </span>
          </button>
        </template>
      </div>
      <div v-else class="px-3 py-3 text-[0.8125rem] text-muted-foreground">
        No blocks match “{{ props.query }}”.
      </div>
      <div
        class="flex shrink-0 items-center gap-3 border-t px-3 py-1.5 text-[0.6875rem] text-muted-foreground select-none"
      >
        <span><span class="font-medium text-foreground/80">↑↓</span> navigate</span>
        <span><span class="font-medium text-foreground/80">↵</span> insert</span>
        <span><span class="font-medium text-foreground/80">esc</span> close</span>
      </div>
    </div>
  </Teleport>
</template>
