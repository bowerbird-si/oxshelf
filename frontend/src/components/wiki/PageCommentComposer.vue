<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { Button, Kbd } from '@/components/ui';
import { modKey } from '@/components/shell/platform';
import { apiJson, cn } from '@/lib/utils';
import {
  commentBodyClass,
  commentHtml,
  commentNodes,
  parseComment,
  type CommentDraft,
  type MentionRef,
} from './commentKit';

/**
 * The comment box: a Markdown textarea with a preview and `@` mentions.
 * It hands the finished comment to its owner as HTML built from escaped text.
 */
const props = withDefaults(
  defineProps<{
    placeholder?: string;
    submitLabel?: string;
    /** Existing comment to edit. */
    initial?: CommentDraft | null;
    busy?: boolean;
    autofocus?: boolean;
    cancellable?: boolean;
    label?: string;
  }>(),
  { placeholder: 'Write a comment…', submitLabel: 'Comment', initial: null, label: 'Comment' },
);

const emit = defineEmits<{
  submit: [html: string];
  cancel: [];
}>();

const MAX_LENGTH = 8000;

const text = ref(props.initial?.text ?? '');
const mentions = ref<MentionRef[]>([...(props.initial?.mentions ?? [])]);
const tab = ref<'write' | 'preview'>('write');
const field = ref<HTMLTextAreaElement | null>(null);

const blocks = computed(() => parseComment(text.value, mentions.value));
const empty = computed(() => text.value.trim().length === 0);
const preview = () => commentNodes(blocks.value);

function fit(): void {
  const element = field.value;
  if (!element) return;
  // CSSOM writes: allowed under `style-src-attr 'none'`.
  element.style.height = 'auto';
  element.style.height = `${Math.min(element.scrollHeight, 320)}px`;
}

watch(text, () => void nextTick(fit));
watch(tab, (value) => {
  if (value === 'write') void nextTick(() => {
    fit();
    field.value?.focus();
  });
  else closeMentions();
});

onMounted(() => {
  fit();
  if (props.autofocus) {
    const element = field.value;
    element?.focus();
    element?.setSelectionRange(element.value.length, element.value.length);
  }
});

function submit(): void {
  if (props.busy || empty.value) return;
  const html = commentHtml(blocks.value);
  if (html) emit('submit', html);
}

function reset(): void {
  text.value = '';
  mentions.value = [];
  tab.value = 'write';
  closeMentions();
}

function focus(): void {
  field.value?.focus();
}

/* ── Mentions ── */

interface MentionRow {
  id: number;
  name: string;
}

const mentionQuery = ref<string | null>(null);
const mentionRows = ref<MentionRow[]>([]);
const mentionActive = ref(0);
const mentionLoading = ref(false);
let mentionStart = 0;
let mentionTimer: ReturnType<typeof setTimeout> | undefined;
let mentionRequest: AbortController | null = null;
let mentionsUnavailable = false;

function closeMentions(): void {
  clearTimeout(mentionTimer);
  mentionRequest?.abort();
  mentionQuery.value = null;
  mentionRows.value = [];
  mentionLoading.value = false;
}

function detectMention(): void {
  const element = field.value;
  if (!element || mentionsUnavailable || element.selectionStart !== element.selectionEnd) {
    closeMentions();
    return;
  }
  const before = element.value.slice(0, element.selectionStart);
  const match = /(?:^|\s)@([^\s@]{0,40})$/u.exec(before);
  if (!match) {
    closeMentions();
    return;
  }
  mentionStart = before.length - match[1].length - 1;
  if (mentionQuery.value === match[1]) return;
  mentionQuery.value = match[1];
  searchMentions(match[1]);
}

function searchMentions(query: string): void {
  clearTimeout(mentionTimer);
  mentionRequest?.abort();
  mentionLoading.value = true;
  mentionTimer = setTimeout(async () => {
    const controller = new AbortController();
    mentionRequest = controller;
    try {
      const result = await apiJson<{ items?: unknown }>(`/ajax/editor/mentions?q=${encodeURIComponent(query)}`, {
        signal: controller.signal,
      });
      if (controller.signal.aborted) return;
      mentionRows.value = (Array.isArray(result?.items) ? result.items : [])
        .filter(
          (row): row is MentionRow =>
            Boolean(row) && Number.isInteger(row.id) && row.id >= 0 && typeof row.name === 'string' && row.name !== '',
        )
        .slice(0, 6);
    } catch (error) {
      if (controller.signal.aborted) return;
      mentionRows.value = [];
      // Without permission to look people up, stop asking.
      const status = (error as { status?: number }).status;
      if (status === 403 || status === 404) mentionsUnavailable = true;
    }
    mentionActive.value = 0;
    mentionLoading.value = false;
  }, 140);
}

function chooseMention(row: MentionRow | undefined): void {
  const element = field.value;
  if (!row || !element) return;
  const end = element.selectionStart;
  const insert = `@${row.name} `;
  text.value = `${text.value.slice(0, mentionStart)}${insert}${text.value.slice(end)}`;
  if (!mentions.value.some((mention) => mention.id === row.id && mention.label === row.name)) {
    mentions.value = [...mentions.value.filter((mention) => mention.label !== row.name), { id: row.id, label: row.name }];
  }
  closeMentions();
  const caret = mentionStart + insert.length;
  void nextTick(() => {
    element.focus();
    element.setSelectionRange(caret, caret);
  });
}

const mentionOpen = computed(() => mentionQuery.value !== null && (mentionRows.value.length > 0 || mentionLoading.value));

/* ── Keys ── */

function wrapSelection(marker: string): void {
  const element = field.value;
  if (!element) return;
  const { selectionStart: start, selectionEnd: end, value } = element;
  const selected = value.slice(start, end);
  text.value = `${value.slice(0, start)}${marker}${selected}${marker}${value.slice(end)}`;
  void nextTick(() => {
    element.focus();
    element.setSelectionRange(start + marker.length, end + marker.length);
  });
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing) return;
  const mod = event.metaKey || event.ctrlKey;
  if (mentionOpen.value && mentionRows.value.length) {
    const count = mentionRows.value.length;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      mentionActive.value = (mentionActive.value + (event.key === 'ArrowDown' ? 1 : -1) + count) % count;
      return;
    }
    if ((event.key === 'Enter' && !mod) || event.key === 'Tab') {
      event.preventDefault();
      chooseMention(mentionRows.value[mentionActive.value]);
      return;
    }
  }
  if (event.key === 'Escape') {
    if (mentionQuery.value !== null) {
      event.preventDefault();
      event.stopPropagation();
      closeMentions();
    } else if (props.cancellable) {
      event.preventDefault();
      event.stopPropagation();
      emit('cancel');
    }
    return;
  }
  if (mod && event.key === 'Enter') {
    event.preventDefault();
    submit();
  } else if (mod && !event.shiftKey && !event.altKey && event.key.toLowerCase() === 'b') {
    event.preventDefault();
    wrapSelection('**');
  } else if (mod && !event.shiftKey && !event.altKey && event.key.toLowerCase() === 'i') {
    event.preventDefault();
    wrapSelection('*');
  }
}

onBeforeUnmount(closeMentions);

defineExpose({ reset, focus });

const tabClass =
  'inline-flex h-6 items-center rounded-md px-2 text-xs font-medium text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-50 aria-selected:bg-muted aria-selected:text-foreground';

/**
 * With nothing to send the button rests as a neutral chip instead of a faded
 * primary, so the shortcut keys inside stay crisp in both states.
 */
const idle = computed(() => empty.value && !props.busy);
const keyClass = computed(() =>
  cn(
    'h-[1.125rem] min-w-[1.125rem] rounded-[4px] px-1 text-[0.625rem]',
    idle.value
      ? 'border-border-strong/80 bg-card text-muted-foreground'
      : 'border-transparent bg-primary-foreground/20 text-primary-foreground',
  ),
);
</script>

<template>
  <div
    class="relative rounded-xl border border-input bg-card shadow-xs transition-[border-color,box-shadow] duration-150 has-[textarea:focus]:border-ring has-[textarea:focus]:ring-[3px] has-[textarea:focus]:ring-ring/30 dark:bg-input/15"
  >
    <textarea
      v-show="tab === 'write'"
      ref="field"
      v-model="text"
      rows="2"
      :maxlength="MAX_LENGTH"
      :placeholder="props.placeholder"
      :aria-label="props.label"
      :readonly="props.busy"
      class="block max-h-80 min-h-[4.25rem] w-full resize-none bg-transparent px-3.5 pt-3 pb-1 text-sm leading-relaxed text-foreground outline-none selection:bg-primary/25 placeholder:text-muted-foreground/75"
      @keydown="onKeydown"
      @input="detectMention"
      @click="detectMention"
      @keyup.left="detectMention"
      @keyup.right="detectMention"
      @blur="closeMentions"
    />
    <div v-if="tab === 'preview'" class="min-h-[4.25rem] px-3.5 pt-3 pb-1" role="tabpanel" aria-label="Preview">
      <p v-if="empty" class="text-sm text-muted-foreground">Nothing to preview yet.</p>
      <div v-else :class="commentBodyClass">
        <component :is="preview" />
      </div>
    </div>

    <div class="flex flex-wrap items-center gap-x-2 gap-y-1.5 px-2 pt-1 pb-2">
      <div class="flex items-center gap-0.5" role="tablist" aria-label="Comment view">
        <button type="button" role="tab" :class="tabClass" :aria-selected="tab === 'write'" @click="tab = 'write'">
          Write
        </button>
        <button
          type="button"
          role="tab"
          :class="tabClass"
          :aria-selected="tab === 'preview'"
          :disabled="empty"
          @click="tab = 'preview'"
        >
          Preview
        </button>
      </div>
      <span class="hidden pl-1 text-xs text-muted-foreground/80 sm:inline">
        Markdown · <span class="font-medium text-muted-foreground">@</span> to mention
      </span>
      <div class="ml-auto flex items-center gap-1.5">
        <Button v-if="props.cancellable" variant="ghost" size="xs" :disabled="props.busy" @click="emit('cancel')">
          Cancel
        </Button>
        <Button
          size="xs"
          :loading="props.busy"
          :disabled="empty || props.busy"
          :class="
            cn(
              'pr-1.5',
              idle &&
                'disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100 disabled:shadow-none disabled:inset-shadow-none',
            )
          "
          @click="submit"
        >
          {{ props.submitLabel }}
          <span class="hidden items-center gap-0.5 pl-0.5 sm:inline-flex" aria-hidden="true">
            <Kbd :class="keyClass">{{ modKey }}</Kbd>
            <Kbd :class="keyClass">↵</Kbd>
          </span>
        </Button>
      </div>
    </div>

    <ul
      v-if="mentionOpen && tab === 'write'"
      role="listbox"
      aria-label="People"
      class="absolute top-full left-2 z-30 mt-1 w-64 max-w-[calc(100%-1rem)] overflow-hidden rounded-lg bg-popover p-1 text-popover-foreground shadow-overlay"
      @mousedown.prevent
    >
      <li v-if="mentionRows.length === 0" class="px-2 py-1.5 text-xs text-muted-foreground">Searching people…</li>
      <li
        v-for="(row, index) in mentionRows"
        :key="row.id"
        role="option"
        :aria-selected="index === mentionActive"
        :class="
          cn(
            'flex h-8 cursor-default items-center gap-2 rounded-md px-2 text-[0.8125rem]',
            index === mentionActive && 'bg-accent text-accent-foreground',
          )
        "
        @mousemove="mentionActive = index"
        @click="chooseMention(row)"
      >
        <span class="text-muted-foreground" aria-hidden="true">@</span>
        <span class="truncate">{{ row.name }}</span>
      </li>
    </ul>
  </div>
</template>
