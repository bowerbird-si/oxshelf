<script setup lang="ts">
import { computed, nextTick, ref, type Component } from 'vue';
import type { Editor } from '@tiptap/core';
import { redo, redoDepth, undo, undoDepth } from '@tiptap/pm/history';
import {
  Bold,
  Check,
  ChevronDown,
  Code,
  Italic,
  Link as LinkIcon,
  Plus,
  Redo2,
  Strikethrough,
  Underline,
  Undo2,
  Unlink,
} from 'lucide-vue-next';
import {
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  Kbd,
  Popover,
  PopoverContent,
  PopoverTrigger,
  Tooltip,
} from '@/components/ui';
import { modKey } from '@/components/shell/platform';
import {
  applyLink,
  availableCommands,
  currentLink,
  normalizeLink,
  removeLink,
  toolButtonClass,
  type BlockCommand,
  type EditorHost,
} from './editorKit';

const props = defineProps<{
  editor: Editor;
  host: EditorHost;
  disabled?: boolean;
}>();

const commands = computed(() => availableCommands(props.host));
const blockTypes = computed(() => commands.value.filter((command) => command.turnInto));
const inserts = computed(() => commands.value.filter((command) => command.insert));

const activeBlock = computed<BlockCommand | null>(() => {
  // Most specific first: a heading inside a callout reads as the heading.
  const order = ['heading-1', 'heading-2', 'heading-3', 'code-block', 'task-list', 'bullet-list', 'ordered-list', 'blockquote', 'callout', 'details', 'paragraph'];
  for (const id of order) {
    const command = blockTypes.value.find((item) => item.id === id);
    if (command?.isActive?.(props.editor)) return command;
  }
  return null;
});

const canUndo = computed(() => undoDepth(props.editor.state) > 0);
const canRedo = computed(() => redoDepth(props.editor.state) > 0);

function history(command: typeof undo): void {
  command(props.editor.state, props.editor.view.dispatch);
  props.editor.commands.focus();
}

interface MarkButton {
  mark: string;
  label: string;
  icon: Component;
  keys: string[];
}

const marks: MarkButton[] = [
  { mark: 'bold', label: 'Bold', icon: Bold, keys: [modKey, 'B'] },
  { mark: 'italic', label: 'Italic', icon: Italic, keys: [modKey, 'I'] },
  { mark: 'underline', label: 'Underline', icon: Underline, keys: [modKey, 'U'] },
  { mark: 'strike', label: 'Strikethrough', icon: Strikethrough, keys: [modKey, '⇧', 'S'] },
  { mark: 'code', label: 'Inline code', icon: Code, keys: [modKey, '⇧', 'E'] },
];

const inCode = computed(() => props.editor.isActive('codeBlock'));

function toggleMark(mark: string): void {
  props.editor.chain().focus().toggleMark(mark).run();
}

function run(command: BlockCommand): void {
  command.run(props.editor, null, props.host);
}

/** Menus hand focus back to the document, not to their trigger. */
function returnFocus(event: Event): void {
  event.preventDefault();
  props.editor.commands.focus();
}

/* ── Link popover ── */

const linkOpen = ref(false);
const linkValue = ref('');
const linkInvalid = ref(false);
const linkInput = ref<HTMLInputElement | null>(null);
const hasLink = computed(() => props.editor.isActive('link'));

function onLinkOpen(open: boolean): void {
  linkOpen.value = open;
  if (!open) return;
  linkValue.value = currentLink(props.editor);
  linkInvalid.value = false;
  void nextTick(() => linkInput.value?.select());
}

function submitLink(): void {
  const href = normalizeLink(linkValue.value);
  if (!href) {
    linkInvalid.value = true;
    return;
  }
  applyLink(props.editor, href);
  linkOpen.value = false;
}

function clearLink(): void {
  removeLink(props.editor);
  linkOpen.value = false;
}
</script>

<template>
  <div
    role="toolbar"
    aria-label="Formatting"
    class="sticky top-13 z-10 border-b bg-background/85 backdrop-blur-md supports-[backdrop-filter]:bg-background/75 print:hidden"
  >
    <div
      class="scrollbar-none mx-auto flex h-10 max-w-[46rem] items-center gap-0.5 overflow-x-auto px-3 sm:px-5"
      :inert="props.disabled"
    >
      <Tooltip content="Undo" :keys="[modKey, 'Z']">
        <button
          type="button"
          :class="toolButtonClass"
          aria-label="Undo"
          :disabled="!canUndo"
          @mousedown.prevent
          @click="history(undo)"
        >
          <Undo2 aria-hidden="true" />
        </button>
      </Tooltip>
      <Tooltip content="Redo" :keys="[modKey, '⇧', 'Z']">
        <button
          type="button"
          :class="toolButtonClass"
          aria-label="Redo"
          :disabled="!canRedo"
          @mousedown.prevent
          @click="history(redo)"
        >
          <Redo2 aria-hidden="true" />
        </button>
      </Tooltip>

      <span class="mx-1.5 h-4 w-px shrink-0 bg-border" aria-hidden="true" />

      <DropdownMenu>
        <DropdownMenuTrigger>
          <Button variant="ghost" size="xs" class="h-7 min-w-28 justify-between gap-1.5 px-2 text-[0.8125rem] text-foreground" aria-label="Block type">
            <span class="flex items-center gap-1.5">
              <component :is="activeBlock?.icon" v-if="activeBlock" class="text-muted-foreground" aria-hidden="true" />
              {{ activeBlock?.label ?? 'Text' }}
            </span>
            <ChevronDown class="size-3! text-muted-foreground" aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent class="w-56" @close-auto-focus="returnFocus">
          <DropdownMenuItem
            v-for="command in blockTypes"
            :key="command.id"
            :text-value="command.label"
            @select="run(command)"
          >
            <component :is="command.icon" aria-hidden="true" />
            <span class="flex-1">{{ command.label }}</span>
            <span v-if="command.hint && activeBlock?.id !== command.id" class="font-mono text-[0.6875rem] text-muted-foreground/80">
              {{ command.hint }}
            </span>
            <Check v-if="activeBlock?.id === command.id" class="size-3.5! text-primary!" aria-hidden="true" />
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <span class="mx-1.5 h-4 w-px shrink-0 bg-border" aria-hidden="true" />

      <Tooltip v-for="item in marks" :key="item.mark" :content="item.label" :keys="item.keys">
        <button
          type="button"
          :class="toolButtonClass"
          :aria-label="item.label"
          :aria-pressed="props.editor.isActive(item.mark)"
          :disabled="inCode"
          @mousedown.prevent
          @click="toggleMark(item.mark)"
        >
          <component :is="item.icon" aria-hidden="true" />
        </button>
      </Tooltip>

      <Popover :open="linkOpen" @update:open="onLinkOpen">
        <Tooltip content="Link" :disabled="linkOpen">
          <PopoverTrigger>
            <button
              type="button"
              :class="toolButtonClass"
              aria-label="Link"
              :aria-pressed="hasLink"
              :disabled="inCode"
              @mousedown.prevent
            >
              <LinkIcon aria-hidden="true" />
            </button>
          </PopoverTrigger>
        </Tooltip>
        <PopoverContent align="start" class="w-80 p-2" @close-auto-focus="returnFocus">
          <form class="flex items-center gap-1.5" @submit.prevent="submitLink">
            <input
              ref="linkInput"
              v-model="linkValue"
              type="text"
              inputmode="url"
              placeholder="Paste or type a link"
              aria-label="Link URL"
              :aria-invalid="linkInvalid || undefined"
              class="h-8 min-w-0 flex-1 rounded-md border border-input bg-card px-2.5 text-[0.8125rem] outline-none transition-[border-color,box-shadow] placeholder:text-muted-foreground/70 focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/30 aria-invalid:border-destructive dark:bg-input/20"
              @input="linkInvalid = false"
            />
            <Button type="submit" size="sm">Apply</Button>
            <Tooltip v-if="hasLink" content="Remove link" side="top">
              <Button variant="ghost" size="icon-sm" aria-label="Remove link" @click="clearLink">
                <Unlink aria-hidden="true" />
              </Button>
            </Tooltip>
          </form>
          <div v-if="linkInvalid" class="px-0.5 pt-1.5 text-xs text-destructive">
            Enter a web address, a path or a mailto link.
          </div>
        </PopoverContent>
      </Popover>

      <span class="mx-1.5 h-4 w-px shrink-0 bg-border" aria-hidden="true" />

      <DropdownMenu>
        <DropdownMenuTrigger>
          <Button variant="ghost" size="xs" class="h-7 gap-1 px-2 text-[0.8125rem] text-foreground">
            <Plus class="text-muted-foreground" aria-hidden="true" />
            Insert
            <ChevronDown class="size-3! text-muted-foreground" aria-hidden="true" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent class="w-72" @close-auto-focus="returnFocus">
          <DropdownMenuItem
            v-for="command in inserts"
            :key="command.id"
            :text-value="command.label"
            class="items-start gap-2.5 py-1.5"
            @select="run(command)"
          >
            <span class="mt-px flex size-7 shrink-0 items-center justify-center rounded-md border bg-card">
              <component :is="command.icon" aria-hidden="true" />
            </span>
            <span class="flex min-w-0 flex-col">
              <span class="leading-5 text-foreground">{{ command.label }}</span>
              <span class="truncate text-xs leading-4 text-muted-foreground">{{ command.description }}</span>
            </span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <span class="ml-auto flex shrink-0 items-center gap-1.5 pl-3 text-xs whitespace-nowrap text-muted-foreground max-md:hidden">
        <Kbd>/</Kbd> commands
        <span class="text-border-strong" aria-hidden="true">·</span>
        <Kbd>[[</Kbd> link a page
      </span>
    </div>
  </div>
</template>
