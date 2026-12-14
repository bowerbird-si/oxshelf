# Sub-pages, wikilinks, and knowledge graph

Organize documentation beyond flat chapters with nested sub-pages, first-class `[[wikilinks]]`, bi-directional backlinks, DOM-safe hover previews, and a permission-filtered local knowledge graph.

## Nested sub-pages

BookStack organizes content into **Shelves → Books → Chapters → Pages**. OxShelf preserves that hierarchy 100% and adds optional **nested sub-pages** under any page (up to **16 levels deep**) stored additively in `oxshelf_page_extensions.parent_page_id` and maintained in the closure table `oxshelf_page_ancestors` (`ancestor_page_id`, `descendant_page_id`, `depth`).

### Key behaviors

- **Cycle and depth enforcement:** Moving a page into itself, into one of its descendants, or beyond depth 16 is rejected inside the domain write lock before any rows change.
- **Atomic moves and ACL updates:** Reparenting a page across books, chapters, or parent pages runs under the domain lock, checks destination permissions, updates `oxshelf_page_ancestors` for the entire subtree, and refreshes `joint_permissions` atomically.
- **Legacy compatibility:** Flat page listing order, priorities, and BookStack REST API routes continue working unchanged, and book/chapter exports deduplicate nested descendants cleanly.

### Child-under-hidden-parent visibility policy

OxShelf enforces a strict hierarchy visibility rule across all web/UI surfaces, knowledge-graph APIs, navigation trees, breadcrumbs, backlinks, hover previews, web search, attachments, restricted images, and exports:

- Parent book visibility is always required.
- If an intermediate chapter or ancestor page is restricted from the viewer, the descendant subtree is not disclosed and hidden ancestor titles are never exposed in breadcrumbs, hover previews, or backlinks.
- Revoking access to an ancestor chapter or parent page immediately hides descendants and their private media/attachments (`Cache-Control: private, no-store`) as well as hover previews (`Cache-Control: private, no-cache` with permission-checked ETags and `Vary: Cookie`) on subsequent requests.
- **BookStack API compatibility exception:** To stay compatible with BookStack's REST API, `/api/search`, `/api/search/book/{id}`, `/api/search/chapter/{id}`, and MCP `search_wiki` use flat entity visibility (`joint_permissions` on each entity directly, without requiring parent-book or ancestor-chapter visibility). Direct page/media fetches still enforce the surface's full permission rules.

## First-class `[[wikilinks]]`

Author cross-links naturally in either Blocks mode (typing `[[` to open the live picker) or Markdown mode:

| Syntax | Resolves to |
| --- | --- |
| `[[Architecture]]` | Page titled `Architecture` in the current book (or uniquely across visible books) |
| `[[Engineering/Architecture]]` | Page titled `Architecture` inside the book with slug `engineering` |
| `[[Architecture#Storage]]` | Heading `Storage` on the target page |
| `[[Architecture|System overview]]` | Link displaying custom alias text `System overview` |

### Link states and lifecycle tracking

Every parsed wikilink is indexed in `oxshelf_wikilinks` with a stable `(resolved_entity_id, resolved_entity_type)` target and an explicit resolution state:

- **`resolved`:** Matches a single published target page. Renaming the target page keeps the link pointing to the same entity ID and updates rendered link URLs automatically.
- **`ambiguous`:** Multiple pages match an unqualified `[[Page]]` target; qualify it with `[[book-slug/Page]]` to disambiguate.
- **`unresolved`:** No page with that name exists yet. Creating or renaming a page to match automatically resolves pending links.
- **`deleted`:** The previously resolved target was moved to the recycle bin or deleted.

## Bi-directional backlinks and hover previews

- **Backlinks panel:** Every page displays incoming links from both `[[wikilinks]]` and standard internal page links in the right drawer (and mobile drawer tabs). Both the linking page and its visible ancestor chain are checked **before** computing counts or applying result limits, so restricted incoming links never increment the visible backlink counter.
- **Hover previews:** Hovering an internal page link or wikilink fetches a permission-checked JSON preview (`Cache-Control: private, no-cache`, `Vary: Cookie`, permission-checked `ETag`) returning title, visible breadcrumb path, plain-text excerpt, workflow status, and last updated timestamp. Previews render exclusively via DOM `textContent` nodes (never `innerHTML`) and invalidate immediately when the page is edited or published inline.

## Local knowledge graph

The reader drawer includes an interactive **Local graph** view centered on the current entity:

- **1-hop and 2-hop neighborhood:** Renders incoming and outgoing visible links (both `[[wikilinks]]` and internal page references) within 1 or 2 hops of the active entity (`?hops=1` or `?hops=2`), bounded at 64 nodes and 128 edges so large wikis stay fast.
- **Strict permission filtering:** Every node, edge, and intermediate hop is filtered through `PermissionApplicator` and hierarchy visibility rules so invisible pages never appear as nodes, edges, or count deltas.
- **Live refresh:** Publishing edits inline updates the open Local graph automatically without reloading the page.

## Workflow status and library filtering

Combine sub-pages and wikilinks with per-page `workflow_status` (`verified`, `in_review`, `outdated`, `draft`) and Library faceted filtering to track documentation freshness across teams:

- Filter `/books` or the Library sidebar by status to find `in_review` or `outdated` pages quickly.
- Toggle status inline on any editable page from the page metadata bar without creating a full content revision.

## Next

- [Block editor, Markdown, and authoring](editor-and-authoring.md) — inline `[[` wikilink picker, block schema, and draft isolation.
- [Hybrid search and near-duplicates](hybrid-search.md) — find related and near-duplicate pages across the knowledge graph.
- [Security](security.md) — hierarchy visibility enforcement and zero-leak invariants.
