<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, type Component } from 'vue';
import type { Editor } from '@tiptap/core';
import {
  ArrowDownToLine,
  ArrowLeftToLine,
  ArrowRightToLine,
  ArrowUpToLine,
  Minus,
  PanelTop,
  Trash2,
} from 'lucide-vue-next';
import { Tooltip } from '@/components/ui';
import { cn } from '@/lib/utils';
import { EDITOR_CHROME_HEIGHT, toolButtonClass, useFloating, type AnchorRect } from './editorKit';
import {
  addTableColumn,
  addTableRow,
  deleteTable,
  deleteTableColumn,
  deleteTableRow,
  isInTable,
  toggleHeaderRow,
} from './tableCommands';

const props = defineProps<{ editor: Editor }>();

const root = ref<HTMLElement | null>(null);
const visible = ref(false);

function tableElement(): HTMLElement | null {
  try {
    const { node } = props.editor.view.domAtPos(props.editor.state.selection.from);
    const element = node instanceof HTMLElement ? node : node.parentElement;
    return element?.closest('table') ?? null;
  } catch {
    return null;
  }
}

const floating = useFloating(
  root,
  (): AnchorRect | null => {
    const table = tableElement();
    if (!table) return null;
    const rect = table.getBoundingClientRect();
    // Follows the table while it is on screen; parks under the bars otherwise.
    if (rect.bottom < EDITOR_CHROME_HEIGHT + 24 || rect.top > window.innerHeight) return null;
    return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.top };
  },
  { side: 'top', align: 'start', gap: 8, minTop: EDITOR_CHROME_HEIGHT },
);

function refresh(): void {
  const next = props.editor.isEditable && isInTable(props.editor) && props.editor.view.hasFocus();
  visible.value = next;
  if (next) void nextTick(floating.update);
}

function onBlur(): void {
  setTimeout(() => {
    if (!root.value?.contains(document.activeElement)) refresh();
  }, 0);
}

onMounted(() => {
  props.editor.on('selectionUpdate', refresh);
  props.editor.on('transaction', refresh);
  props.editor.on('focus', refresh);
  props.editor.on('blur', onBlur);
});
onBeforeUnmount(() => {
  props.editor.off('selectionUpdate', refresh);
  props.editor.off('transaction', refresh);
  props.editor.off('focus', refresh);
  props.editor.off('blur', onBlur);
});

interface Action {
  label: string;
  icon: Component;
  run: () => unknown;
  danger?: boolean;
}

const rowActions: Action[] = [
  { label: 'Insert row above', icon: ArrowUpToLine, run: () => addTableRow(props.editor, 0) },
  { label: 'Insert row below', icon: ArrowDownToLine, run: () => addTableRow(props.editor, 1) },
  { label: 'Delete row', icon: Minus, run: () => deleteTableRow(props.editor), danger: true },
];
const columnActions: Action[] = [
  { label: 'Insert column left', icon: ArrowLeftToLine, run: () => addTableColumn(props.editor, 0) },
  { label: 'Insert column right', icon: ArrowRightToLine, run: () => addTableColumn(props.editor, 1) },
  { label: 'Delete column', icon: Minus, run: () => deleteTableColumn(props.editor), danger: true },
];

const dangerClass = 'hover:bg-destructive/10 hover:text-destructive';
const labelClass = 'px-1.5 text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase select-none';
</script>

<template>
  <Teleport to="body">
    <div
      v-if="visible"
      ref="root"
      role="toolbar"
      aria-label="Table"
      :style="floating.style.value"
      :class="
        cn(
          'fixed z-30 flex items-center gap-0.5 rounded-lg bg-popover p-1 text-popover-foreground shadow-overlay transition-opacity duration-100',
          floating.placed.value ? 'opacity-100' : 'pointer-events-none opacity-0',
        )
      "
      @mousedown.prevent
    >
      <span :class="labelClass">Row</span>
      <Tooltip v-for="action in rowActions" :key="action.label" :content="action.label" side="top">
        <button
          type="button"
          :class="cn(toolButtonClass, action.danger && dangerClass)"
          :aria-label="action.label"
          @click="action.run()"
        >
          <component :is="action.icon" aria-hidden="true" />
        </button>
      </Tooltip>
      <span class="mx-1 h-4 w-px shrink-0 bg-border" aria-hidden="true" />
      <span :class="labelClass">Column</span>
      <Tooltip v-for="action in columnActions" :key="action.label" :content="action.label" side="top">
        <button
          type="button"
          :class="cn(toolButtonClass, action.danger && dangerClass)"
          :aria-label="action.label"
          @click="action.run()"
        >
          <component :is="action.icon" aria-hidden="true" />
        </button>
      </Tooltip>
      <span class="mx-1 h-4 w-px shrink-0 bg-border" aria-hidden="true" />
      <Tooltip content="Toggle header row" side="top">
        <button
          type="button"
          :class="toolButtonClass"
          aria-label="Toggle header row"
          @click="toggleHeaderRow(props.editor)"
        >
          <PanelTop aria-hidden="true" />
        </button>
      </Tooltip>
      <Tooltip content="Delete table" side="top">
        <button
          type="button"
          :class="cn(toolButtonClass, dangerClass)"
          aria-label="Delete table"
          @click="deleteTable(props.editor)"
        >
          <Trash2 aria-hidden="true" />
        </button>
      </Tooltip>
    </div>
  </Teleport>
</template>
