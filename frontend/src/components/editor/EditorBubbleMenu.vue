<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch, type Component } from 'vue';
import type { Editor } from '@tiptap/core';
import { NodeSelection } from '@tiptap/pm/state';
import { useEventListener } from '@vueuse/core';
import {
  Bold,
  Check,
  Code,
  Heading2,
  Heading3,
  Italic,
  Link as LinkIcon,
  Strikethrough,
  TextQuote,
  Underline,
  Unlink,
  X,
} from 'lucide-vue-next';
import { cn } from '@/lib/utils';
import {
  applyLink,
  currentLink,
  EDITOR_CHROME_HEIGHT,
  normalizeLink,
  rangeRect,
  removeLink,
  useFloating,
} from './editorKit';

const props = defineProps<{ editor: Editor }>();

const root = ref<HTMLElement | null>(null);
const visible = ref(false);
const linkMode = ref(false);
const linkValue = ref('');
const linkInvalid = ref(false);
const linkInput = ref<HTMLInputElement | null>(null);
/** The menu waits for the pointer to be released, so it never chases a drag. */
let selecting = false;

const floating = useFloating(
  root,
  () => {
    const { from, to } = props.editor.state.selection;
    return rangeRect(props.editor, from, to);
  },
  { side: 'top', align: 'center', gap: 8, minTop: EDITOR_CHROME_HEIGHT },
);

function focusInside(): boolean {
  return Boolean(root.value?.contains(document.activeElement));
}

function shouldShow(): boolean {
  const { editor } = props;
  if (!editor.isEditable || selecting) return false;
  const { selection, doc } = editor.state;
  if (selection.empty || selection instanceof NodeSelection) return false;
  const { $from, $to, from, to } = selection;
  if (!$from.parent.isTextblock || $from.parent.type.spec.code || $to.parent.type.spec.code) return false;
  if (!doc.textBetween(from, to, ' ').trim()) return false;
  return editor.view.hasFocus() || focusInside();
}

function refresh(): void {
  const next = shouldShow();
  if (!next) linkMode.value = false;
  visible.value = next;
  if (next) void nextTick(floating.update);
}

function onBlur(): void {
  // Focus may be moving into the link field.
  setTimeout(refresh, 0);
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

useEventListener(
  () => props.editor.view.dom,
  'pointerdown',
  () => {
    selecting = true;
    visible.value = false;
  },
);
useEventListener(window, 'pointerup', () => {
  if (!selecting) return;
  selecting = false;
  setTimeout(refresh, 0);
});

watch(linkMode, () => void nextTick(floating.update));

/* ── Marks ── */

const marks: { mark: string; label: string; icon: Component }[] = [
  { mark: 'bold', label: 'Bold', icon: Bold },
  { mark: 'italic', label: 'Italic', icon: Italic },
  { mark: 'underline', label: 'Underline', icon: Underline },
  { mark: 'strike', label: 'Strikethrough', icon: Strikethrough },
  { mark: 'code', label: 'Inline code', icon: Code },
];

function toggleMark(mark: string): void {
  props.editor.chain().focus().toggleMark(mark).run();
}

const hasLink = computed(() => props.editor.isActive('link'));

/* ── Turn into ── */

const turns: { label: string; icon: Component; active: () => boolean; run: () => void }[] = [
  {
    label: 'Heading 2',
    icon: Heading2,
    active: () => props.editor.isActive('heading', { level: 2 }),
    run: () => props.editor.chain().focus().toggleNode('heading', 'paragraph', { level: 2 }).run(),
  },
  {
    label: 'Heading 3',
    icon: Heading3,
    active: () => props.editor.isActive('heading', { level: 3 }),
    run: () => props.editor.chain().focus().toggleNode('heading', 'paragraph', { level: 3 }).run(),
  },
  {
    label: 'Quote',
    icon: TextQuote,
    active: () => props.editor.isActive('blockquote'),
    run: () => props.editor.chain().focus().toggleWrap('blockquote').run(),
  },
];

/* ── Link editor ── */

function openLink(): void {
  linkValue.value = currentLink(props.editor);
  linkInvalid.value = false;
  linkMode.value = true;
  void nextTick(() => linkInput.value?.select());
}

function closeLink(): void {
  linkMode.value = false;
  props.editor.commands.focus();
}

function submitLink(): void {
  const href = normalizeLink(linkValue.value);
  if (!href) {
    linkInvalid.value = true;
    return;
  }
  applyLink(props.editor, href);
  linkMode.value = false;
}

function clearLink(): void {
  removeLink(props.editor);
  linkMode.value = false;
}

const buttonClass =
  'inline-flex size-7 shrink-0 items-center justify-center rounded-md text-background/75 outline-none transition-colors hover:bg-background/15 hover:text-background focus-visible:ring-2 focus-visible:ring-background/60 aria-pressed:bg-background/20 aria-pressed:text-background dark:text-popover-foreground/75 dark:hover:bg-accent dark:hover:text-popover-foreground dark:focus-visible:ring-ring/60 dark:aria-pressed:bg-primary/25 dark:aria-pressed:text-popover-foreground [&_svg]:size-4';
</script>

<template>
  <Teleport to="body">
    <div
      v-if="visible"
      ref="root"
      role="toolbar"
      aria-label="Text formatting"
      :style="floating.style.value"
      :class="
        cn(
          'fixed z-40 flex items-center gap-0.5 rounded-lg bg-foreground p-1 text-background shadow-overlay transition-opacity duration-100 dark:bg-popover dark:text-popover-foreground',
          floating.placed.value ? 'opacity-100' : 'opacity-0',
        )
      "
      @mousedown="($event.target as HTMLElement).tagName !== 'INPUT' && $event.preventDefault()"
    >
      <template v-if="!linkMode">
        <button
          v-for="item in marks"
          :key="item.mark"
          type="button"
          :class="buttonClass"
          :aria-label="item.label"
          :title="item.label"
          :aria-pressed="props.editor.isActive(item.mark)"
          @click="toggleMark(item.mark)"
        >
          <component :is="item.icon" aria-hidden="true" />
        </button>
        <button
          type="button"
          :class="buttonClass"
          aria-label="Link"
          title="Link"
          :aria-pressed="hasLink"
          @click="openLink"
        >
          <LinkIcon aria-hidden="true" />
        </button>
        <span class="mx-0.5 h-4 w-px shrink-0 bg-background/20 dark:bg-border" aria-hidden="true" />
        <button
          v-for="item in turns"
          :key="item.label"
          type="button"
          :class="buttonClass"
          :aria-label="item.label"
          :title="item.label"
          :aria-pressed="item.active()"
          @click="item.run()"
        >
          <component :is="item.icon" aria-hidden="true" />
        </button>
      </template>

      <form v-else class="flex items-center gap-0.5" @submit.prevent="submitLink">
        <LinkIcon class="mx-1.5 size-3.5 shrink-0 opacity-60" aria-hidden="true" />
        <input
          ref="linkInput"
          v-model="linkValue"
          type="text"
          inputmode="url"
          placeholder="Paste or type a link"
          aria-label="Link URL"
          :aria-invalid="linkInvalid || undefined"
          class="h-7 w-56 max-w-[52vw] bg-transparent text-[0.8125rem] text-background outline-none placeholder:text-background/45 aria-invalid:text-red-300 dark:text-popover-foreground dark:placeholder:text-muted-foreground/70 dark:aria-invalid:text-destructive"
          @input="linkInvalid = false"
          @keydown.esc.prevent.stop="closeLink"
        />
        <button type="submit" :class="buttonClass" aria-label="Apply link" title="Apply">
          <Check aria-hidden="true" />
        </button>
        <button
          v-if="hasLink"
          type="button"
          :class="buttonClass"
          aria-label="Remove link"
          title="Remove link"
          @click="clearLink"
        >
          <Unlink aria-hidden="true" />
        </button>
        <button type="button" :class="buttonClass" aria-label="Cancel" title="Cancel" @click="closeLink">
          <X aria-hidden="true" />
        </button>
      </form>
    </div>
  </Teleport>
</template>
