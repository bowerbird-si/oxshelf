# ADR 0005: OxShelf M2 split — common M2-base plus independent M2a/M2b/M2c/M2d PRs

- **Date:** 2026-12-06
- **Status:** Accepted

## Context

OxShelf M2 (`GIN-4907`) brings BookStack's full authoring, media, collaboration, and search experience to Rust while keeping BookStack's unmodified vanilla TypeScript/JS components (`public/dist/`) and adding BookStack's verified 62-file legacy TinyMCE static bundle (`public/libs/tinymce/`). Two new reusable `bowerbird-si` crates (`laravel-rust-markdown` and `laravel-rust-html-to-markdown`) are being built concurrently as standalone ports.

Reviewing the M1 web layer revealed two structural coupling points before fanning out M2 tracks:
1. `crates/oxshelf/src/web/mod.rs` currently buffers all request bodies under 4 MiB, discards named multipart file uploads, drops JSON arrays, and flattens repeated query params (`types[]`, `filters[...]`).
2. M2a (search + references), M2b (tags + comments + sorting + templates), and M2c (images + S3 + attachments) would otherwise collide in `web/mod.rs` and in cross-domain reindexing/reference-update calls.

## Decision

1. **Zero private Markdown forks (§10C):** OxShelf M2 depends strictly on published `laravel-rust-markdown = "0.1"` and `laravel-rust-html-to-markdown = "0.1"`, expressing BookStack's `<s>` strikethrough, priority-10 `task-list-item`, and 5 custom HTML-to-Markdown converters purely through those crates' public APIs.
2. **Staged M2 delivery starting with a common `M2-base` PR:**
   - **M2-base (`feat/gin-4907-m2-base`):** Land first into `main`. Upgrades `web/mod.rs` request parsing (streaming bounded multipart uploads honoring `FILE_UPLOAD_SIZE_LIMIT`, typed JSON arrays/objects, repeated query params while preserving CSRF + `_method`), defines modular route registration slots and transaction-scoped domain lifecycle hooks (tag/entity search reindexing, rename/move reference rewrites), reserves separate module/test files per track, copies & verifies all 62 TinyMCE files in `public/libs/tinymce/` (`scripts/verify-assets.sh`), and serves `/libs/tinymce/...` through the confined static asset route.
   - **M2a (`feat/gin-4907-m2a-search-and-refs`):** `search_terms` indexer & BookStack query parser (`SearchIndex`, `SearchOptions`, `SearchRunner`, `SearchResultsFormatter`, backfill), 3-pass `PageIncludeParser` (section tag retention + active-ancestry cycle guard), `CrossLinkParser` (entity + page-permalink resolvers) & `ReferenceStore`/`ReferenceUpdater`, and search/references routes.
   - **M2b (`feat/gin-4907-m2b-comments-tags-templates-sorting`):** Tags (`TagRepo`), templates (`PageTemplateController`), exact 10 `SortRuleOperation` rules & `BookSorter`, comments & `@mentions` (`local_id` allocation, root-only archiving, `mention_history` columns), favourites & watches (`favourites`/`watches` tables), and `/preferences/*` routes.
   - **M2c (`feat/gin-4907-m2c-media-images-attachments`):** All 4 image storage modes (`local`, `local_secure`, `local_secure_restricted` authorization matrix, working SigV4 S3 backend tested against a local mock S3 server), `laravel-rust-image` thumbnail pipeline, draw.io endpoints, and attachments (`WebSafeMimeSniffer` prefix sniffing + RFC 9110 `Range`/`If-Range`/`HEAD`).
   - **M2d (`feat/gin-4907-m2d-editors-and-markdown`):** Pin published `laravel-rust-markdown = "0.1"` & `laravel-rust-html-to-markdown = "0.1"`, wire all 3 editors (`wysiwyg2024`, `wysiwyg` TinyMCE, `markdown` CodeMirror 6) + `markdown-clean` vs `markdown-stable` (`EditorChange`) + draw.io + `/help/{tinymce,wysiwyg}` + `DELETE /page-revisions/user-drafts/{pageId}` + cross-feature integration tests combining M2a + M2b + M2c + M2d on live MariaDB/MySQL.

## Consequences

- `M2-base` eliminates merge conflicts and request-parser blockers before M2a/M2b/M2c fan out in parallel.
- Every PR builds and passes tests cleanly against `main`, stays Astra-auditable, and matches pinned BookStack `v26.09.3` contracts byte-for-byte.
