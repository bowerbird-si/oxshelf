# 0015 — OxShelf v2 physical page extensions, hierarchy permissions, and document authority

Date: 2026-12-10
Status: Accepted
Linear: GIN-4914, GIN-5057

## Context

OxShelf v2 introduces optional nested sub-pages, first-class `[[wikilinks]]`, page workflow status, and a unified Tiptap/ProseMirror block editor backed by a Rust validator/renderer while remaining compatible with BookStack v26.09.3's composite `entities (id, type)`, `entity_page_data (page_id)`, and `page_revisions (id)` schema, as well as BookStack's REST API, MCP tools, ZIP/PDF/HTML/Markdown exports, and legacy Lexical (`wysiwyg2024`), TinyMCE (`wysiwyg`), and Markdown pages.

## Decision

1. **Physical v2 extension tables (all prefixed and tracked in `oxshelf_migrations`):**
   - `oxshelf_page_extensions`: keyed by `page_id` (`PRIMARY KEY`, matching `entity_page_data.page_id`), storing `parent_page_id`, `workflow_status` (`verified` | `in_review` | `outdated` | `draft` — strictly separate from BookStack's owner-private `entity_page_data.draft` flag), `status_updated_at`, `status_updated_by`, `frontmatter`, `doc`, `doc_schema_version`, `doc_source_hash`, and the page-wide `draft_generation` high-water mark.
   - `oxshelf_page_ancestors`: closure table keyed by `(ancestor_page_id, descendant_page_id)` with `depth` (universal across Postgres, SQLite, and MySQL; `ltree` deferred until measured).
   - `oxshelf_revision_docs`: keyed by `revision_id` (`PRIMARY KEY`, matching `page_revisions.id`), storing `doc`, `doc_schema_version`, and monotonic `draft_generation`.
   - `oxshelf_wikilinks`: storing explicit wikilink resolution state (`resolved` | `ambiguous` | `unresolved` | `deleted`), composite target `(to_id, to_type)`, and anchor alongside BookStack's `references` table.
   - Always preserve composite `(id, type)` identity in polymorphic queries and test with colliding numeric IDs across entity types.
2. **Hierarchy & link visibility policy:**
   - Preserve Shelf -> Book -> Chapter -> Page as default navigation while allowing sub-pages up to depth 16 with cycle prevention.
   - Follow BookStack's parent-navigation policy: a page is accessible only when its owning book and ancestor chain satisfy visibility rules; hidden ancestors are never exposed through direct reads, breadcrumbs, tree branches, backlinks, hover previews, graphs, or exports.
   - Serialize concurrent page moves and parent ACL changes under the domain lock, verify destination write permission, update placement/closure/descendant permissions atomically, preserve flat legacy priority order, and never emit duplicate descendants in book/chapter exports.
   - Apply visibility to both endpoints and every intermediate hop **before** counts or limits on backlinks and bounded neighborhood graphs; invalidate hover preview caches on ACL or content mutations.
3. **Internal `oxshelf_core::doc` module & single source-of-truth contract:**
   - Implement the ProseMirror JSON schema validator, deterministic HTML renderer, and HTML/Markdown converters as an internal module (`crates/oxshelf-core/src/doc/`) with `cargo-fuzz` targets (`doc_validate_render`, `doc_roundtrip`), avoiding an unapproved new crates.io crate name.
   - Reject unknown nodes, marks, or attributes with `422 Unprocessable Entity` and enforce strict bounds on node count, nesting depth, text length, table dimensions, drawing payloads, and output bytes. Pass rendered HTML through the HTML purifier before persistence.
   - Keep `{{@123#section}}` page includes **symbolic** in stored `doc`, derived `entity_page_data.html`, search terms, and embeddings; resolve includes on output using the **reader's** permissions.
   - **Draft isolation & conflict control:**
     - Autosaving a published page writes content only to the actor's private `update_draft` revision and its block sidecar. Autosave and publish both check the observed page revision and draft generation under the domain lock. A legacy private draft is projected from its own source and uses its revision ID as its generation until upgraded.
     - Save and discard advance the page-wide draft counter so that a replacement autosave cannot reuse a discarded generation. An unpublished page uses that counter directly for its owner-private draft.
     - Publishing checks the existing `revision_count` under lock and atomically updates `oxshelf_page_extensions.doc`, derived `entity_page_data.html`/`text`/`markdown`, `page_revisions`, `oxshelf_revision_docs`, and `references` in one transaction. Include document-only edits in revision change detection.
     - Non-UI writers (REST API, MCP tools, ZIP imports, revision restores) must deterministically regenerate or explicitly invalidate `oxshelf_page_extensions.doc` in the same write transaction so `doc` and `html` never silently diverge.
     - Preserve `#bkmrk-…` IDs, verbatim Markdown, and legacy Lexical/TinyMCE constructs through no-op edits, surfacing explicit conversion-loss warnings before a destructive publish. Reopening a private autosave still reports losses from the legacy published source until canonical content is published.
4. **Permission-safe optional hybrid search & outbound isolation:**
   - Embeddings are disabled by default (`EMBEDDINGS_PROVIDER=none`). When enabled, define one authoritative eligible candidate relation per surface matching `search/query.rs` (role aggregation, owner exceptions, private drafts, parent navigation, soft deletion, search filters) and apply exact vector scoring over that relation so hidden pages cause zero change in visible IDs, ordering, scores, counts, or pagination. Collapse chunks to pages before RRF fusion and version embeddings by `(content_revision, model, dimensions)`.
   - Isolate embeddings provider endpoints and credentials from webhook SSRF allowlists. Sign exact webhook bytes with timestamp, stable delivery ID, key rotation, no cross-origin redirects, and omitted response excerpts by default. Recheck recipient permissions and subscriptions at watch-digest send time.

## Consequences

- Existing BookStack v26.09.3 data, REST/MCP clients, and exports continue working seamlessly while v2 gains structured editing, sub-pages, wikilinks, and optional semantic search without security or fidelity regressions.
