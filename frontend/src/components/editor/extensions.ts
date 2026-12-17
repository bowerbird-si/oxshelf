import { Extension, markInputRule, textblockTypeInputRule, wrappingInputRule, type AnyExtension } from '@tiptap/core'
import Placeholder from '@tiptap/extension-placeholder'
import { VueNodeViewRenderer } from '@tiptap/vue-3'
import { Plugin, PluginKey, TextSelection } from '@tiptap/pm/state'
import { Decoration, DecorationSet } from '@tiptap/pm/view'
import type { Node as PMNode } from '@tiptap/pm/model'
import { common, createLowlight } from 'lowlight'
import type { Component } from 'vue'
import { schemaExtensions } from '../../editor-schema.js'
import { renderMermaidSvg } from '../../lib/mermaid'

const lowlight = createLowlight(common)

export const CODE_LANGUAGES = [
  { value: '', label: 'Plain text' },
  { value: 'bash', label: 'Bash / Shell' },
  { value: 'c', label: 'C' },
  { value: 'cpp', label: 'C++' },
  { value: 'css', label: 'CSS' },
  { value: 'diff', label: 'Diff' },
  { value: 'dockerfile', label: 'Dockerfile' },
  { value: 'go', label: 'Go' },
  { value: 'graphql', label: 'GraphQL' },
  { value: 'html', label: 'HTML / XML' },
  { value: 'ini', label: 'INI / TOML' },
  { value: 'java', label: 'Java' },
  { value: 'javascript', label: 'JavaScript' },
  { value: 'json', label: 'JSON' },
  { value: 'kotlin', label: 'Kotlin' },
  { value: 'markdown', label: 'Markdown' },
  { value: 'php', label: 'PHP' },
  { value: 'python', label: 'Python' },
  { value: 'ruby', label: 'Ruby' },
  { value: 'rust', label: 'Rust' },
  { value: 'scss', label: 'SCSS' },
  { value: 'sql', label: 'SQL' },
  { value: 'swift', label: 'Swift' },
  { value: 'typescript', label: 'TypeScript' },
  { value: 'yaml', label: 'YAML' },
] as const

interface HastNode {
  type: string
  value?: string
  properties?: { className?: string[] }
  children?: HastNode[]
}

function collectDecorations(
  nodes: HastNode[],
  pos: number,
  classes: string[],
  out: Decoration[],
): number {
  let cursor = pos
  for (const node of nodes) {
    if (node.type === 'text' && typeof node.value === 'string') {
      const len = node.value.length
      if (len > 0 && classes.length > 0) {
        out.push(Decoration.inline(cursor, cursor + len, { class: classes.join(' ') }))
      }
      cursor += len
    } else if (node.type === 'element' && Array.isArray(node.children)) {
      const nextClasses = [...classes, ...(node.properties?.className ?? [])]
      cursor = collectDecorations(node.children, cursor, nextClasses, out)
    }
  }
  return cursor
}

function buildCodeDecorations(doc: PMNode): DecorationSet {
  const decorations: Decoration[] = []
  doc.descendants((node, pos) => {
    if (node.type.name !== 'codeBlock') return
    const text = node.textContent
    if (!text || text.length > 64_000) return
    const rawLang = typeof node.attrs.language === 'string' ? node.attrs.language.toLowerCase().trim() : ''
    const lang = rawLang === 'sh' ? 'bash' : rawLang === 'yml' ? 'yaml' : rawLang === 'ts' ? 'typescript' : rawLang === 'js' ? 'javascript' : rawLang === 'rs' ? 'rust' : rawLang === 'toml' ? 'ini' : rawLang
    if (!lang || !lowlight.registered(lang)) return
    try {
      const tree = lowlight.highlight(lang, text) as unknown as { children?: HastNode[] }
      if (Array.isArray(tree.children)) {
        collectDecorations(tree.children, pos + 1, [], decorations)
      }
    } catch {
      // Fall back to plain text rendering on highlight failure
    }
  })
  return DecorationSet.create(doc, decorations)
}

const codeHighlightKey = new PluginKey<DecorationSet>('oxCodeHighlight')

const OxCodeHighlight = Extension.create({
  name: 'oxCodeHighlight',
  addProseMirrorPlugins() {
    return [
      new Plugin<DecorationSet>({
        key: codeHighlightKey,
        state: {
          init: (_, state) => buildCodeDecorations(state.doc),
          apply(tr, oldSet) {
            return tr.docChanged ? buildCodeDecorations(tr.doc) : oldSet
          },
        },
        props: {
          decorations(state) {
            return codeHighlightKey.getState(state) ?? DecorationSet.empty
          },
        },
      }),
    ]
  },
})

/**
 * The Markdown importer keeps the soft break that follows a task item's
 * checkbox, so the item's text starts with a newline. Under the editor's
 * `pre-wrap` that is an empty first line and the box floats above its text.
 * The run is collapsed with a decoration; the document itself is untouched,
 * so an unedited page still publishes as a no-op.
 */
function buildSoftLeadDecorations(doc: PMNode): DecorationSet {
  const decorations: Decoration[] = []
  doc.descendants((node, pos) => {
    if (node.type.name !== 'taskItem') return
    const block = node.firstChild
    if (!block || !block.isTextblock || block.type.spec.code) return
    const text = block.firstChild
    if (!text || !text.isText || !text.text) return
    const lead = /^[ \t]*\n\s*/u.exec(text.text)?.[0]
    if (!lead || lead.length >= block.content.size) return
    // +1 enters the task item, +1 enters its first text block.
    decorations.push(Decoration.inline(pos + 2, pos + 2 + lead.length, { class: 'ox-soft-lead' }))
  })
  return DecorationSet.create(doc, decorations)
}

const softLeadKey = new PluginKey<DecorationSet>('oxSoftLead')

const OxSoftLead = Extension.create({
  name: 'oxSoftLead',
  addProseMirrorPlugins() {
    return [
      new Plugin<DecorationSet>({
        key: softLeadKey,
        state: {
          init: (_, state) => buildSoftLeadDecorations(state.doc),
          apply(tr, oldSet) {
            return tr.docChanged ? buildSoftLeadDecorations(tr.doc) : oldSet
          },
        },
        props: {
          decorations(state) {
            return softLeadKey.getState(state) ?? DecorationSet.empty
          },
        },
      }),
    ]
  },
})

export interface EditorTriggerState {
  kind: 'slash' | 'wikilink' | 'mention'
  query: string
  from: number
  to: number
  coords: { left: number; top: number; bottom: number }
}

const triggerKey = new PluginKey('oxTriggers')

function detectTrigger(state: { selection: { empty: boolean; $from: { pos: number; parent: PMNode; parentOffset: number } } }): Omit<EditorTriggerState, 'coords'> | null {
  const { selection } = state
  if (!selection.empty) return null
  const { $from } = selection
  if ($from.parent.type.spec.code || !$from.parent.isTextblock) return null
  const textBefore = $from.parent.textBetween(0, $from.parentOffset, '\uFFFC', '\uFFFC')

  // Check [[wikilink
  const wikiMatch = textBefore.match(/\[\[([^[\]\n]{0,80})$/)
  if (wikiMatch) {
    const query = wikiMatch[1] ?? ''
    const from = $from.pos - wikiMatch[0].length
    return { kind: 'wikilink', query, from, to: $from.pos }
  }

  // Check @mention (at start or after whitespace)
  const mentionMatch = textBefore.match(/(?:^|\s)@([^\s@]{0,40})$/)
  if (mentionMatch) {
    const query = mentionMatch[1] ?? ''
    const from = $from.pos - query.length - 1
    return { kind: 'mention', query, from, to: $from.pos }
  }

  // Check /slash command (at start of empty paragraph or after whitespace)
  const slashMatch = textBefore.match(/(?:^|\s)\/([a-zA-Z0-9_-]{0,32})$/)
  if (slashMatch) {
    const query = slashMatch[1] ?? ''
    const from = $from.pos - query.length - 1
    return { kind: 'slash', query, from, to: $from.pos }
  }

  return null
}

function createTriggerExtension(onTrigger: (state: EditorTriggerState | null) => void) {
  return Extension.create({
    name: 'oxTriggers',
    addProseMirrorPlugins() {
      return [
        new Plugin({
          key: triggerKey,
          view() {
            return {
              update(view) {
                const match = detectTrigger(view.state)
                if (!match) {
                  onTrigger(null)
                  return
                }
                try {
                  const coords = view.coordsAtPos(match.from)
                  onTrigger({
                    ...match,
                    coords: { left: coords.left, top: coords.top, bottom: coords.bottom },
                  })
                } catch {
                  onTrigger(null)
                }
              },
              destroy() {
                onTrigger(null)
              },
            }
          },
        }),
      ]
    },
  })
}

const OxEditingErgonomics = Extension.create({
  name: 'oxEditingErgonomics',
  addInputRules() {
    const { schema } = this.editor
    const rules = []
    if (schema.nodes.codeBlock) {
      rules.push(
        textblockTypeInputRule({
          find: /^```([a-zA-Z0-9_+.#-]{0,32})[\s\n]$/,
          type: schema.nodes.codeBlock,
          getAttributes: (m) => ({ language: m[1] || null }),
        }),
      )
    }
    if (schema.nodes.blockquote) {
      rules.push(
        wrappingInputRule({
          find: /^>\s$/,
          type: schema.nodes.blockquote,
        }),
      )
    }
    if (schema.nodes.taskList && schema.nodes.taskItem) {
      rules.push(
        wrappingInputRule({
          find: /^-\s\[([ xX]?)\]\s$/,
          type: schema.nodes.taskItem,
          getAttributes: (m) => ({ checked: (m[1] ?? '').toLowerCase() === 'x' }),
        }),
      )
    }
    if (schema.marks.bold) {
      rules.push(markInputRule({ find: /(?:^|\s)(\*\*([^*]+)\*\*)$/, type: schema.marks.bold }))
    }
    if (schema.marks.italic) {
      rules.push(markInputRule({ find: /(?:^|\s)(\*([^*]+)\*)$/, type: schema.marks.italic }))
    }
    if (schema.marks.code) {
      rules.push(markInputRule({ find: /(?:^|\s)(`([^`]+)`)$/, type: schema.marks.code }))
    }
    if (schema.marks.strike) {
      rules.push(markInputRule({ find: /(?:^|\s)(~~([^~]+)~~)$/, type: schema.marks.strike }))
    }
    return rules
  },
  addKeyboardShortcuts() {
    return {
      Tab: () => {
        const { state, view } = this.editor
        const { $from } = state.selection
        if ($from.parent.type.name === 'codeBlock') {
          view.dispatch(state.tr.insertText('  '))
          return true
        }
        // Navigate to next table cell on Tab
        for (let d = $from.depth; d > 0; d--) {
          const name = $from.node(d).type.name
          if (name === 'tableCell' || name === 'tableHeader') {
            const afterCell = $from.after(d)
            const nextPos = Math.min(afterCell + 2, state.doc.content.size - 1)
            const $next = state.doc.resolve(nextPos)
            view.dispatch(state.tr.setSelection(TextSelection.near($next)).scrollIntoView())
            return true
          }
        }
        return false
      },
      'Mod-Alt-1': () => this.editor.chain().focus().setNode('heading', { level: 1 }).run(),
      'Mod-Alt-2': () => this.editor.chain().focus().setNode('heading', { level: 2 }).run(),
      'Mod-Alt-3': () => this.editor.chain().focus().setNode('heading', { level: 3 }).run(),
      'Mod-Alt-0': () => this.editor.chain().focus().setNode('paragraph').run(),
      'Mod-Shift-e': () => this.editor.chain().focus().toggleMark('code').run(),
      'Mod-Shift-s': () => this.editor.chain().focus().toggleMark('strike').run(),
    }
  },
})

export interface OxEditorExtensionOptions {
  nodeViews?: Partial<Record<string, Component>>
  placeholder?: string
  onTrigger?: (state: EditorTriggerState | null) => void
}

/**
 * Builds OxShelf's TipTap v3 extensions by wrapping the audited canonical
 * `editor-schema.js` extensions with Vue NodeViews, lowlight syntax
 * highlighting, Markdown input rules, placeholder, and floating triggers.
 */
export function buildOxEditorExtensions(options: OxEditorExtensionOptions = {}): AnyExtension[] {
  const base = schemaExtensions(renderMermaidSvg) as AnyExtension[]
  const nodeViews = options.nodeViews ?? {}

  const enhanced = base.map((ext) => {
    const viewComponent = nodeViews[ext.name]
    if (!viewComponent) return ext
    return (ext as AnyExtension & { extend: (cfg: Record<string, unknown>) => AnyExtension }).extend({
      addNodeView() {
        return VueNodeViewRenderer(viewComponent)
      },
    })
  })

  enhanced.push(
    Placeholder.configure({
      placeholder: ({ node }) => {
        if (node.type.name === 'heading') {
          return `Heading ${node.attrs.level ?? 1}`
        }
        return options.placeholder ?? "Type '/' for commands, '[[' to link a page, or start writing…"
      },
      includeChildren: true,
    }),
    OxCodeHighlight,
    OxSoftLead,
    OxEditingErgonomics,
  )

  if (options.onTrigger) {
    enhanced.push(createTriggerExtension(options.onTrigger))
  }

  return enhanced
}
