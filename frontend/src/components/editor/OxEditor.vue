<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, provide, ref, shallowRef, watch, type ShallowRef } from 'vue';
import { EditorContent, useEditor, type Editor } from '@tiptap/vue-3';
import type { JSONContent } from '@tiptap/core';
import { useDebounceFn, useEventListener } from '@vueuse/core';
import { FileText, Search } from 'lucide-vue-next';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, Skeleton, cspNonce } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { cn } from '@/lib/utils';
import { buildOxEditorExtensions, type EditorTriggerState } from './extensions';
import {
  BLOCK_COMMANDS,
  OX_EDITOR_HOST,
  editorRequest,
  markdownOutline,
  textStats,
  validIncludeTarget,
  type DocStats,
  type EditorHost,
  type EditorMode,
  type OutlineItem,
  type PickedImage,
} from './editorKit';
import EditorBubbleMenu from './EditorBubbleMenu.vue';
import EditorMentionMenu from './EditorMentionMenu.vue';
import EditorSlashMenu from './EditorSlashMenu.vue';
import EditorToolbar from './EditorToolbar.vue';
import EditorWikilinkMenu from './EditorWikilinkMenu.vue';
const MarkdownSourceEditor = defineAsyncComponent(() => import('./MarkdownSourceEditor.vue'));
import MediaPickerDialog from './MediaPickerDialog.vue';
import TableToolbar from './TableToolbar.vue';
import CalloutNodeView from './nodeViews/CalloutNodeView.vue';
import CodeBlockNodeView from './nodeViews/CodeBlockNodeView.vue';
import DetailsNodeView from './nodeViews/DetailsNodeView.vue';
import DrawingNodeView from './nodeViews/DrawingNodeView.vue';
import ImageNodeView from './nodeViews/ImageNodeView.vue';
import MermaidNodeView from './nodeViews/MermaidNodeView.vue';
import TaskItemNodeView from './nodeViews/TaskItemNodeView.vue';

/**
 * The writing canvas: title, body and every floating tool. One instance serves
 * one mode for its whole life; the page remounts it (by key) whenever the
 * document is replaced, which also gives the visual editor a clean history.
 */
const props = defineProps<{
  pageId: number;
  mode: EditorMode;
  title: string;
  /** TipTap JSON of the document, read once when the canvas mounts. */
  content: unknown;
  markdown: string;
  locked?: boolean;
}>();

const emit = defineEmits<{
  'update:title': [value: string];
  'update:markdown': [value: string];
  'blocks-changed': [];
  save: [];
}>();

const { app } = useAuth();

/* ── Host services for commands and node views ── */

const mediaOpen = ref(false);
const includeOpen = ref(false);
let pendingImage: ((image: PickedImage) => void) | null = null;
let pendingInclude: ((target: string) => void) | null = null;

const host: EditorHost = {
  pickImage(onPick) {
    pendingImage = onPick;
    mediaOpen.value = true;
  },
  pickIncludeTarget(onPick) {
    pendingInclude = onPick;
    includeOpen.value = true;
  },
  drawioEnabled: Boolean(app.value?.drawioEnabled),
};
provide(OX_EDITOR_HOST, host);

/* ── Triggers: "/", "[[" and "@" ── */

type MenuHandle = { onKeyDown(event: KeyboardEvent): boolean };

const trigger = shallowRef<EditorTriggerState | null>(null);
const slashMenu = ref<MenuHandle | null>(null);
const wikilinkMenu = ref<MenuHandle | null>(null);
const mentionMenu = ref<MenuHandle | null>(null);
/** A trigger the author closed with Escape stays closed until they move on. */
let dismissed: string | null = null;

const signature = (state: EditorTriggerState) => `${state.kind}:${state.from}`;

function setTrigger(next: EditorTriggerState | null): void {
  if (!next) {
    dismissed = null;
    if (trigger.value) trigger.value = null;
    return;
  }
  if (dismissed === signature(next)) {
    if (trigger.value) trigger.value = null;
    return;
  }
  dismissed = null;
  const now = trigger.value;
  if (now && now.kind === next.kind && now.from === next.from && now.to === next.to && now.query === next.query) return;
  trigger.value = next;
}

function dismissTrigger(): void {
  if (trigger.value) dismissed = signature(trigger.value);
  trigger.value = null;
}

const triggerRange = computed(() =>
  trigger.value ? { from: trigger.value.from, to: trigger.value.to } : { from: 0, to: 0 },
);

function activeMenu(): MenuHandle | null {
  switch (trigger.value?.kind) {
    case 'slash':
      return slashMenu.value;
    case 'wikilink':
      return wikilinkMenu.value;
    case 'mention':
      return mentionMenu.value;
    default:
      return null;
  }
}

/* ── Visual editor ── */

const stats = shallowRef<DocStats>({ words: 0, characters: 0, minutes: 0 });
const outline = shallowRef<OutlineItem[]>([]);

function readFacts(): void {
  if (props.mode === 'markdown') {
    stats.value = textStats(props.markdown);
    outline.value = markdownOutline(props.markdown);
    return;
  }
  const instance = editor.value;
  if (!instance || instance.isDestroyed) return;
  const { doc } = instance.state;
  stats.value = textStats(doc.textBetween(0, doc.content.size, '\n', ' '));
  const items: OutlineItem[] = [];
  doc.descendants((node, pos) => {
    if (node.type.name === 'heading') {
      items.push({ text: node.textContent.trim(), level: Number(node.attrs.level) || 1, pos });
      return false;
    }
    return !node.isTextblock;
  });
  outline.value = items;
}
const scheduleFacts = useDebounceFn(readFacts, 300);

const editor: ShallowRef<Editor | undefined> =
  props.mode === 'blocks'
    ? useEditor({
        extensions: buildOxEditorExtensions({
          nodeViews: {
            codeBlock: CodeBlockNodeView,
            callout: CalloutNodeView,
            details: DetailsNodeView,
            mermaid: MermaidNodeView,
            blockImage: ImageNodeView,
            image: ImageNodeView,
            drawing: DrawingNodeView,
            taskItem: TaskItemNodeView,
          },
          onTrigger: (next) => setTrigger(next && editor.value?.isFocused ? next : null),
        }),
        content: (props.content as JSONContent | null) ?? { type: 'doc', content: [{ type: 'paragraph' }] },
        editable: !props.locked,
        injectNonce: cspNonce(),
        editorProps: {
          attributes: {
            class: 'ox-prose tiptap',
            role: 'textbox',
            'aria-multiline': 'true',
            'aria-label': 'Page content',
            spellcheck: 'true',
          },
          handleKeyDown: (_view, event) => {
            if (!trigger.value) return false;
            const menu = activeMenu();
            if (menu) return menu.onKeyDown(event);
            if (event.key === 'Escape') {
              dismissTrigger();
              return true;
            }
            return false;
          },
        },
        onCreate: readFacts,
        onUpdate: () => {
          emit('blocks-changed');
          void scheduleFacts();
        },
        onBlur: () => setTrigger(null),
      })
    : shallowRef(undefined);

watch(
  () => props.locked,
  (locked) => editor.value?.setEditable(!locked, false),
);
watch(
  () => props.markdown,
  () => {
    if (props.mode === 'markdown') void scheduleFacts();
  },
);

/* ── Title ── */

const titleInput = ref<HTMLTextAreaElement | null>(null);

function fitTitle(): void {
  const element = titleInput.value;
  if (!element) return;
  // CSSOM writes: allowed under `style-src-attr 'none'`.
  element.style.height = 'auto';
  element.style.height = `${element.scrollHeight}px`;
}

function onTitleInput(event: Event): void {
  const element = event.target as HTMLTextAreaElement;
  const value = element.value.replace(/[\r\n]+/gu, ' ');
  if (value !== element.value) element.value = value;
  emit('update:title', value);
  fitTitle();
}

function onTitleKeydown(event: KeyboardEvent): void {
  if (event.isComposing) return;
  if (event.key === 'Enter' || (event.key === 'ArrowDown' && atTitleEnd())) {
    if (event.metaKey || event.ctrlKey) return;
    event.preventDefault();
    focus('start');
  }
}

function atTitleEnd(): boolean {
  const element = titleInput.value;
  return Boolean(element && element.selectionStart === element.value.length && element.selectionEnd === element.value.length);
}

watch(() => props.title, () => void nextTick(fitTitle));
useEventListener(window, 'resize', fitTitle, { passive: true });

onMounted(() => {
  fitTitle();
  readFacts();
  // A new page starts on its title; an existing one is ready to read first.
  if (!props.title.trim() || props.title.trim() === 'New Page') {
    titleInput.value?.focus();
    titleInput.value?.select();
  }
});

/* ── Canvas ── */

function focus(position: 'start' | 'end' = 'end'): void {
  if (editor.value) editor.value.commands.focus(position);
  else markdownHost.value?.querySelector<HTMLElement>('.cm-content')?.focus();
}

const markdownHost = ref<HTMLElement | null>(null);
/** The lazily loaded CodeMirror source editor (Markdown mode only). */
const markdownSource = ref<{ insertAtCursor(text: string, options?: { block?: boolean }): boolean } | null>(null);

/** A click in the empty space around the text lands in the document. */
function onCanvasPointer(event: MouseEvent): void {
  if (event.target !== event.currentTarget || event.button !== 0 || !editor.value || props.locked) return;
  event.preventDefault();
  editor.value.commands.focus('end');
}

/* ── Media ── */

function markdownImage(image: PickedImage): string {
  const alt = image.alt.replace(/[[\]\\]/gu, '\\$&');
  const src = /[\s()<>]/u.test(image.src) ? `<${image.src.replace(/[<>]/gu, encodeURIComponent)}>` : image.src;
  return `![${alt}](${src})`;
}

function openMedia(): void {
  if (props.locked) return;
  if (editor.value) {
    BLOCK_COMMANDS.find((command) => command.id === 'image')?.run(editor.value, null, host);
    return;
  }
  host.pickImage((image) => {
    insertMarkdown(markdownImage(image));
  });
}

/** Markdown mode: at the caret as its own paragraph, or at the end when no caret was placed. */
function insertMarkdown(text: string): boolean {
  if (props.mode !== 'markdown' || props.locked) return false;
  if (markdownSource.value?.insertAtCursor(text, { block: true })) return true;
  const existing = props.markdown.replace(/\s+$/u, '');
  const block = text.replace(/\s+$/u, '');
  emit('update:markdown', existing ? `${existing}\n\n${block}\n` : `${block}\n`);
  return true;
}

function onImagePicked(image: PickedImage): void {
  const pick = pendingImage;
  pendingImage = null;
  pick?.(image);
}

watch(mediaOpen, (open) => {
  if (!open) void nextTick(() => (pendingImage = null));
});

/* ── Include a page ── */

interface IncludeRow {
  id: number | bigint;
  name: string;
  book_name: string;
}

const includeQuery = ref('');
const includeRows = ref<IncludeRow[]>([]);
const includeLoading = ref(false);
const includeActive = ref(0);
const includeList = ref<HTMLElement | null>(null);
let includeTimer: ReturnType<typeof setTimeout> | undefined;
let includeRequest: AbortController | null = null;

function searchIncludes(delay: number): void {
  clearTimeout(includeTimer);
  includeRequest?.abort();
  includeLoading.value = true;
  includeTimer = setTimeout(async () => {
    const controller = new AbortController();
    includeRequest = controller;
    try {
      const result = await editorRequest<{ items?: unknown }>(
        `/ajax/editor/wikilinks?q=${encodeURIComponent(includeQuery.value.trim())}`,
        { signal: controller.signal },
      );
      if (controller.signal.aborted) return;
      includeRows.value = (Array.isArray(result.items) ? result.items : []).filter(
        (row): row is IncludeRow =>
          Boolean(row) &&
          (typeof row.id === 'number' || typeof row.id === 'bigint') &&
          row.id !== props.pageId &&
          typeof row.name === 'string' &&
          typeof row.book_name === 'string',
      );
    } catch {
      if (controller.signal.aborted) return;
      includeRows.value = [];
    }
    includeActive.value = 0;
    includeLoading.value = false;
  }, delay);
}

watch(includeOpen, (open) => {
  if (open) {
    includeQuery.value = '';
    includeRows.value = [];
    searchIncludes(0);
  } else {
    clearTimeout(includeTimer);
    includeRequest?.abort();
    void nextTick(() => (pendingInclude = null));
  }
});
watch(includeQuery, () => {
  if (includeOpen.value) searchIncludes(160);
});

function chooseInclude(row: IncludeRow | undefined): void {
  if (!row) return;
  const body = String(row.id);
  if (!validIncludeTarget(body)) return;
  const pick = pendingInclude;
  pendingInclude = null;
  includeOpen.value = false;
  // Wait for the dialog to hand focus back before the editor takes it.
  void nextTick(() => pick?.(`{{@${body}}}`));
}

function onIncludeKeydown(event: KeyboardEvent): void {
  const count = includeRows.value.length;
  if (event.key === 'Enter') {
    event.preventDefault();
    chooseInclude(includeRows.value[includeActive.value]);
    return;
  }
  if (count === 0) return;
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    includeActive.value = (includeActive.value + (event.key === 'ArrowDown' ? 1 : -1) + count) % count;
    void nextTick(() =>
      includeList.value?.querySelector<HTMLElement>('[data-active="true"]')?.scrollIntoView({ block: 'nearest' }),
    );
  }
}

onBeforeUnmount(() => {
  clearTimeout(includeTimer);
  includeRequest?.abort();
});

/* ── Surface for the page ── */

function getJSON(): Record<string, unknown> | null {
  const instance = editor.value;
  return instance && !instance.isDestroyed ? (instance.getJSON() as Record<string, unknown>) : null;
}

function insertContent(content: unknown): boolean {
  const instance = editor.value;
  if (!instance || instance.isDestroyed) return false;
  return instance
    .chain()
    .focus()
    .insertContent(content as JSONContent | JSONContent[])
    .run();
}

function jumpTo(item: OutlineItem): void {
  const instance = editor.value;
  if (!instance || item.pos === null) return;
  const pos = Math.min(item.pos + 1, instance.state.doc.content.size);
  // The inspector closes first; let it release focus.
  setTimeout(() => instance.chain().focus().setTextSelection(pos).scrollIntoView().run(), 60);
}

defineExpose({ editor, stats, outline, getJSON, insertContent, insertMarkdown, openMedia, focus, jumpTo });
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col" data-ox-editor :data-mode="props.mode">
    <EditorToolbar v-if="editor" :editor="editor" :host="host" :disabled="props.locked" />

    <div class="flex-1" :class="editor && 'cursor-text'" @mousedown="onCanvasPointer">
      <div
        :class="
          cn(
            'mx-auto w-full cursor-auto px-6 pt-10',
            props.mode === 'markdown' ? 'max-w-[54rem] pb-16' : 'max-w-[43rem]',
          )
        "
      >
        <slot name="alerts" />

        <textarea
          ref="titleInput"
          :value="props.title"
          rows="1"
          maxlength="255"
          placeholder="Untitled"
          aria-label="Page title"
          autocomplete="off"
          spellcheck="true"
          :readonly="props.locked"
          class="block w-full resize-none overflow-hidden border-0 bg-transparent p-0 text-[2rem] leading-[1.2] font-semibold tracking-[-0.02em] text-foreground outline-none placeholder:text-muted-foreground/45"
          @input="onTitleInput"
          @keydown="onTitleKeydown"
        />

        <EditorContent v-if="editor" :editor="editor" class="mt-6" />

        <div v-else-if="props.mode === 'markdown'" ref="markdownHost" class="mt-6">
          <MarkdownSourceEditor
            ref="markdownSource"
            :model-value="props.markdown"
            :disabled="props.locked"
            placeholder="Write Markdown…"
            @update:model-value="emit('update:markdown', $event)"
            @save="emit('save')"
          />
        </div>

        <div v-else class="mt-8 flex flex-col gap-3" aria-hidden="true">
          <Skeleton class="h-4 w-11/12" />
          <Skeleton class="h-4 w-4/5" />
          <Skeleton class="h-4 w-2/3" />
        </div>
      </div>
    </div>

    <template v-if="editor">
      <EditorBubbleMenu v-if="!props.locked" :editor="editor" />
      <TableToolbar v-if="!props.locked" :editor="editor" />
      <EditorSlashMenu
        v-if="trigger?.kind === 'slash'"
        ref="slashMenu"
        :editor="editor"
        :host="host"
        :query="trigger.query"
        :range="triggerRange"
        @close="dismissTrigger"
      />
      <EditorWikilinkMenu
        v-else-if="trigger?.kind === 'wikilink'"
        ref="wikilinkMenu"
        :editor="editor"
        :query="trigger.query"
        :range="triggerRange"
        @close="dismissTrigger"
      />
      <EditorMentionMenu
        v-else-if="trigger?.kind === 'mention'"
        ref="mentionMenu"
        :editor="editor"
        :query="trigger.query"
        :range="triggerRange"
        @close="dismissTrigger"
      />
    </template>

    <MediaPickerDialog v-model:open="mediaOpen" :page-id="props.pageId" @select="onImagePicked" />

    <Dialog v-model:open="includeOpen">
      <DialogContent position="top" class="gap-0 overflow-hidden p-0" :show-close="false">
        <DialogHeader class="sr-only">
          <DialogTitle>Include a page</DialogTitle>
          <DialogDescription>The content of the page you pick appears inside this one.</DialogDescription>
        </DialogHeader>
        <div class="flex items-center gap-2.5 border-b px-4">
          <Search class="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          <input
            v-model="includeQuery"
            type="text"
            maxlength="120"
            placeholder="Include the content of a page…"
            aria-label="Search pages to include"
            autocomplete="off"
            class="h-12 w-full min-w-0 bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground"
            @keydown="onIncludeKeydown"
          />
        </div>
        <div ref="includeList" class="max-h-72 overflow-y-auto p-1.5">
          <div v-if="includeLoading && includeRows.length === 0" class="flex flex-col gap-1.5 p-1.5">
            <Skeleton v-for="index in 3" :key="index" class="h-9" />
          </div>
          <p v-else-if="includeRows.length === 0" class="px-3 py-6 text-center text-[0.8125rem] text-muted-foreground">
            {{ includeQuery.trim() ? 'No pages match your search.' : 'No pages to include yet.' }}
          </p>
          <button
            v-for="(row, index) in includeRows"
            v-else
            :key="String(row.id)"
            type="button"
            :data-active="index === includeActive"
            class="flex w-full items-center gap-2.5 rounded-md px-2.5 py-2 text-left outline-none data-[active=true]:bg-accent"
            @mousemove="includeActive = index"
            @click="chooseInclude(row)"
          >
            <FileText class="size-4 shrink-0 text-page" aria-hidden="true" />
            <span class="min-w-0 flex-1 truncate text-[0.8125rem] font-medium text-foreground">{{ row.name }}</span>
            <span class="max-w-[40%] shrink-0 truncate text-xs text-muted-foreground">{{ row.book_name }}</span>
          </button>
        </div>
      </DialogContent>
    </Dialog>
  </div>
</template>
