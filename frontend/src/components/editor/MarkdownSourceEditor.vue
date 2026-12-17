<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { EditorState } from '@codemirror/state'
import { EditorView, drawSelection, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, placeholder as cmPlaceholder } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands'
import { markdown } from '@codemirror/lang-markdown'
import { cspNonce } from '@/components/ui/variants'

const props = defineProps<{
  modelValue: string
  disabled?: boolean
  placeholder?: string
}>()

const emit = defineEmits<{
  'update:modelValue': [value: string]
  save: []
}>()

const hostRef = ref<HTMLElement | null>(null)
let view: EditorView | null = null
let syncingFromProp = false
/** True once the writer has placed a caret; before that an insert belongs at the end. */
let caretPlaced = false

const editorTheme = EditorView.theme({
  '&': {
    backgroundColor: 'transparent',
    color: 'var(--foreground)',
    fontSize: '0.9rem',
    minHeight: '480px',
    fontFamily: 'var(--font-mono)',
  },
  '.cm-content': {
    padding: '1.25rem 0',
    caretColor: 'var(--primary)',
    lineHeight: '1.7',
  },
  '.cm-line': {
    padding: '0 1.25rem',
  },
  '.cm-gutters': {
    backgroundColor: 'transparent',
    color: 'color-mix(in oklab, var(--muted-foreground) 72%, transparent)',
    borderRight: '1px solid var(--border)',
    paddingLeft: '0.25rem',
    paddingRight: '0.5rem',
    fontSize: '0.8125rem',
    fontVariantNumeric: 'tabular-nums',
    userSelect: 'none',
  },
  '.cm-lineNumbers .cm-gutterElement': {
    minWidth: '2.25rem',
  },
  '.cm-placeholder': {
    color: 'color-mix(in oklab, var(--muted-foreground) 62%, transparent)',
  },
  '.cm-activeLine': {
    backgroundColor: 'color-mix(in oklab, var(--muted) 45%, transparent)',
  },
  '.cm-activeLineGutter': {
    backgroundColor: 'transparent',
    color: 'var(--foreground)',
  },
  '&.cm-focused': {
    outline: 'none',
  },
  '.cm-selectionBackground, ::selection': {
    backgroundColor: 'color-mix(in oklab, var(--primary) 26%, transparent) !important',
  },
  '.cm-cursor': {
    borderLeftColor: 'var(--primary)',
    borderLeftWidth: '1.5px',
  },
})

function createEditor() {
  if (!hostRef.value) return
  const nonce = cspNonce()
  const state = EditorState.create({
    doc: props.modelValue ?? '',
    extensions: [
      ...(nonce ? [EditorView.cspNonce.of(nonce)] : []),
      lineNumbers(),
      highlightActiveLine(),
      highlightActiveLineGutter(),
      drawSelection(),
      history(),
      markdown(),
      EditorView.lineWrapping,
      EditorState.readOnly.of(Boolean(props.disabled)),
      cmPlaceholder(props.placeholder ?? 'Write Markdown…'),
      keymap.of([
        {
          key: 'Mod-s',
          run: () => {
            emit('save')
            return true
          },
        },
        indentWithTab,
        ...defaultKeymap,
        ...historyKeymap,
      ]),
      editorTheme,
      EditorView.domEventHandlers({
        focus: () => {
          caretPlaced = true
        },
      }),
      EditorView.updateListener.of((update) => {
        if (update.docChanged && !syncingFromProp) {
          emit('update:modelValue', update.state.doc.toString())
        }
      }),
    ],
  })
  view = new EditorView({ state, parent: hostRef.value })
}

onMounted(createEditor)

watch(
  () => props.modelValue,
  (next) => {
    if (!view) return
    const current = view.state.doc.toString()
    if (next === current) return
    syncingFromProp = true
    view.dispatch({
      changes: { from: 0, to: current.length, insert: next ?? '' },
    })
    syncingFromProp = false
  },
)

/**
 * Inserts at the caret, replacing any selection. With `block`, the text is
 * set apart as its own paragraph: blank lines are added only where missing.
 * Returns false when there is no caret to insert at (the source was never
 * focused), so the caller can append instead.
 */
function insertAtCursor(text: string, options: { block?: boolean } = {}): boolean {
  if (!view || !caretPlaced) return false
  const { doc, selection } = view.state
  const { from, to } = selection.main
  let insert = text
  if (options.block) {
    const before = doc.sliceString(Math.max(0, from - 2), from)
    const after = doc.sliceString(to, Math.min(doc.length, to + 2))
    const lead = from === 0 || before.endsWith('\n\n') ? '' : before.endsWith('\n') ? '\n' : '\n\n'
    const trail = after.startsWith('\n\n') ? '' : after.startsWith('\n') || to === doc.length ? '\n' : '\n\n'
    insert = `${lead}${text.replace(/\s+$/u, '')}${trail}`
  }
  view.dispatch({
    changes: { from, to, insert },
    selection: { anchor: from + insert.length },
    scrollIntoView: true,
    userEvent: 'input',
  })
  view.focus()
  return true
}

defineExpose({ insertAtCursor })

onBeforeUnmount(() => {
  view?.destroy()
  view = null
})
</script>

<template>
  <div
    ref="hostRef"
    class="overflow-hidden rounded-xl border border-input bg-card/60 shadow-xs transition-[border-color,box-shadow] duration-150 focus-within:border-ring focus-within:ring-[3px] focus-within:ring-ring/25 dark:bg-input/10"
    :class="disabled ? 'opacity-60 pointer-events-none' : ''"
  />
</template>
