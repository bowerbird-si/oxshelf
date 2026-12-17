# Block editor, Markdown, and authoring

Author wiki pages with OxShelf's inline Tiptap block editor, CodeMirror 6 Markdown source mode, Mermaid diagrams, drawings, media uploads, workflow status, and full BookStack legacy compatibility.

## Inline authoring experience

OxShelf ships a strict-CSP Inertia.js v3 + Vue 3 reading and authoring shell powered by Reka UI, Tailwind CSS v4, and TipTap v3. Reading a page loads **zero editor JavaScript**; the self-hosted `PageEdit` and `MarkdownSourceEditor` ES modules (`public/dist/app/assets/`) lazy-load only when you enter edit mode.

### Keyboard shortcuts

| Context | Shortcut | Action |
| --- | --- | --- |
| Reading a page | `E` | Enter inline edit mode in place |
| Reading a page | `Cmd+K` / `Ctrl+K` | Open quick-jump command palette |
| Reading a page | `[` | Toggle left navigation rail |
| Editing a page | `/` | Open block slash command menu |
| Editing a page | `[[` | Open permission-filtered wikilink picker |
| Editing a page | `@` | Open user mention picker |
| Editing a page | `Cmd+Enter` / `Ctrl+Enter` | Publish changes |
| Editing a page | `Esc` | Cancel editing (prompts if unsaved edits exist) |

Inside the block editor, a left block handle opens a block action menu (turn blocks into headings, lists, callouts, quotes, or code blocks, insert below, duplicate, or delete), and selecting text opens a floating formatting toolbar without cluttering the page with a persistent chrome bar.

## Switching between Blocks and Markdown

Pages authored in Markdown can switch freely between the Tiptap **Blocks** editor and **CodeMirror 6 Markdown** source mode:

- **Blocks mode** edits the canonical ProseMirror JSON document (`oxshelf_core::doc`, `doc_schema_version = 1`) and renders clean HTML on save.
- **Markdown mode** edits verbatim Markdown source with syntax highlighting (switch to **Blocks** mode to inspect rendered blocks), keeping Markdown the authoritative source on publish.
- **Conversion-loss guard:** If switching modes or publishing from Markdown would drop a block feature that Markdown cannot represent losslessly (such as an embedded drawing scene), OxShelf pauses and asks for explicit confirmation before committing the conversion.

## Legacy BookStack editor compatibility

Existing BookStack v26.09.3 pages created with **Lexical (`wysiwyg2024`)**, **TinyMCE (`wysiwyg`)**, or **Markdown (`markdown`)** open and save cleanly:

- Heading anchor IDs (`#bkmrk-…`) are preserved across edits and copy/paste so existing bookmarks and `[[Page#Heading]]` links stay valid.
- Legacy HTML or Markdown pages opened without body changes preserve their existing canonical document or verbatim source without silent rewriting.
- Legacy editor routes remain available as fallbacks (`?editor=wysiwyg`, `?editor=markdown-clean`) when an operator or user needs them.

## Canonical document schema and bounds (`oxshelf_core::doc`)

Every block-edited document is validated in Rust against `oxshelf_core::doc` (`doc_schema_version = 1`) before persistence. Unknown node types, unknown mark types, unknown attributes, and disallowed URL schemes are rejected with HTTP `422`.

### Supported nodes and marks

- **Core blocks:** `doc`, `paragraph`, `text`, `heading` (levels 1–6 with validated anchor IDs), `bulletList`, `orderedList`, `listItem`, `taskList`, `taskItem`, `hardBreak`, `blockquote`, `codeBlock`, `horizontalRule`, `table` (with `colspan`/`rowspan` normalization), and `image`.
- **OxShelf blocks and inline nodes:** `callout` (`info`, `success`, `warning`, `danger`), `details` (collapsible disclosure), `drawing` (legacy draw.io diagrams and preserved Excalidraw scene payloads with preview image URLs), `includeTag` (`{{@123#section}}`), `wikilink`, `mention`, and `mermaid`.
- **Marks:** `bold`, `italic`, `strike`, `code`, `underline`, and `link` (strict `http:`, `https:`, `mailto:`, and relative/fragment URL allowlist).

### Hard resource bounds

To prevent denial-of-service payloads, `oxshelf_core::doc::parse_and_validate` enforces strict server-side limits on every save:

| Resource | Hard limit |
| --- | --- |
| Serialized JSON document size | 2 MiB (`2,097,152` bytes) |
| Total nodes per document | 10,000 nodes |
| Maximum nesting depth | 32 levels |
| Single text node length | 128 KiB |
| Table dimensions | 500 rows, 64 columns, 5,000 total cells (subject to the 10,000-node ceiling) |
| Embedded drawing scene payload | 512 KiB |
| Mermaid diagram source | 64 KiB |

After validation, `doc::render_html` produces deterministic Basecoat-styled HTML and passes it unconditionally through `laravel-rust-purifier` before storing the derived `entity_page_data.html` projection (`APP_CONTENT_FILTERING=false` applies only to legacy raw HTML routes, not canonical block documents).

## Viewer-aware page includes (`{{@id#section}}`)

Page includes stay **symbolic** in stored `doc` JSON, stored `entity_page_data.html`, `search_terms`, and semantic embeddings. OxShelf resolves `{{@123#section}}` only at render time using the **viewing user's** permissions, so a restricted target page can never leak into a cached projection, search snippet, or another user's view.

## Draft isolation and optimistic concurrency

OxShelf protects published pages and concurrent editors through three coordinated invariants:

1. **Private autosave drafts:** Debounced autosave (every 2 seconds) on a published page writes exclusively to the author's private `update_draft` revision (`oxshelf_revision_docs`), leaving the live published page untouched until you explicitly press **Publish**.
2. **Monotonic `draft_generation`:** Each `(page_id, user_id)` draft carries a monotonic counter in `oxshelf_draft_generations` so out-of-order autosave responses or two open tabs by the same user cannot silently overwrite newer edits.
3. **Optimistic `revision_count` lock on publish:** Publishing checks `revision_count` inside the domain write lock and atomically updates `oxshelf_page_extensions.doc`, `entity_page_data` (`html`, `text`, `markdown`), `page_revisions`, `oxshelf_revision_docs`, `references`, and `oxshelf_wikilinks` in one transaction. If a co-author or API/MCP client published a newer version in the meantime, OxShelf surfaces a conflict banner instead of silently overwriting their work.

Non-UI writers (REST API `PUT /api/pages/{id}`, MCP `update_page`, ZIP import, and revision restore) regenerate or invalidate `oxshelf_page_extensions.doc` inside the same database transaction so `doc` and `html` can never drift out of sync.

## Diagrams, drawings, and media

- **Mermaid diagrams:** Rendered client-side with the pinned self-hosted Mermaid bundle (`securityLevel: 'strict'`, `htmlLabels: false`) and collision-free render IDs so diagram cleanup can never touch page headings or shell chrome.
- **Drawings:** Supports legacy BookStack draw.io drawings (controlled by `DRAWIO` and `DISABLE_EXTERNAL_SERVICES`). In the block editor, the `drawing` node displays a drawing's preview image URL and preserves embedded Excalidraw scene JSON losslessly across edits, autosave, and publish (without an embedded interactive Excalidraw canvas editor).
- **Media and attachments:** Uploaded through CSRF-protected `/ajax/ui/pages/{id}/attachments` and `/ajax/images/*` endpoints honoring `FILE_UPLOAD_SIZE_LIMIT`, `OXSHELF_UPLOAD_SPOOL_LIMIT_MIB`, and all four storage modes (`local`, `local_secure`, `local_secure_restricted`, `s3`). Every upload, deletion, and preview checks page edit and media permissions live under the domain lock.

## Workflow status and frontmatter

Each page can carry an optional editorial **workflow status** (`verified`, `in_review`, `outdated`, or `draft`) and structured JSON **frontmatter** in `oxshelf_page_extensions`:

- Editorial `workflow_status` is completely separate from BookStack's owner-private `entity_page_data.draft` flag (an unpublished page draft remains private to its author regardless of workflow status).
- Editors update status inline from the page metadata strip via `/ajax/ui/pages/{id}/status`, and readers can filter books and libraries by workflow status.

## Next

- [Sub-pages, wikilinks, and knowledge graph](knowledge-graph.md) — nested page hierarchies, backlinks, hover previews, and graph views.
- [Hybrid search and near-duplicates](hybrid-search.md) — optional semantic RRF ranking and section-level search anchors.
- [Security](security.md) — HTML purification, CSP nonces, and upload authorization guarantees.
