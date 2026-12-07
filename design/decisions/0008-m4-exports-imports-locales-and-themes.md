# 0008: M4 exports (PDF/ZIP/HTML/Markdown/Plaintext), ZIP import, 53 locales, and Visual Theme System

- **Date:** 2026-12-07
- **Status:** Accepted
- **Linear:** GIN-4909

## Context

OxShelf M1–M3 (`9a40196`) covers the unified wiki domain, authorization, editors, search, media storage (`local`, `local_secure`, `local_secure_restricted`, `s3`), attachments, collaboration, all 60 non-export/non-import REST API routes, audit logging, SSRF-hardened webhooks, watches, and queued email notifications against BookStack `v26.09.3` (`bf680915`).

M4 completes BookStack's export, portable ZIP import, visual revision diff, internationalization, and visual theming surfaces:

1. **Exports (5 formats × 3 entity types × web + REST API = 30 routes):** HTML, PDF, Markdown, Plaintext, and portable BookStack ZIP for pages, chapters, and books.
2. **ZIP Import (5 web + 5 REST API routes):** BookStack-compatible portable ZIP upload, validation, preview, execution, and cleanup with URL and draw.io reference rewriting.
3. **Visual HTML Revision Diffs:** Replace M1's placeholder revision diff with published `laravel-rust-htmldiff` (MIT port of `ssddanbrown/htmldiff v2.0.0`, `GIN-4922`), followed by `laravel-rust-purifier` output filtering matching BookStack's `PageRevisionController`.
4. **53 Locales & Auto-Detection:** Complete BookStack's 53-locale catalog wiring including `APP_AUTO_LANG_PUBLIC` guest auto-detection, English-phrase-keyed JS editor translations, and RTL direction (`ar`, `fa`, `he`).
5. **Visual Theme System & ViewBlock Layouts:** BookStack `themes/<APP_THEME>/` view/icon/lang/public overrides, theme modules (`themes/<APP_THEME>/modules/<mod>/`), `GET /theme/{theme}/{path}`, `CustomHtmlHeadContentProvider` (web CSP nonces on `<script>` + `<style>` vs export script stripping), `ThemeViews` adjacent includes (`render_before` / `render_after`), `ViewBlockManager` / `ViewBlockPreferences` (`/layouts/{location}`), and read-only `oxshelf theme-migrate --preflight` CLI diagnostics.

## Decisions

### 1. PDF generation on `laravel-rust-pdf 0.1.0` plus external command hooks

- **Built-in engine (`dompdf` equivalent):** Depend on published `laravel-rust-pdf = "0.1"` (`laravel-rust-pdf-core` pure-Rust MIT HTML5 + CSS Paged Media -> PDF 1.7 renderer) with **zero Chromium or WeasyPrint bundled**.
- **Explicit BookStack defaults (overriding `laravel-rust-pdf 0.1.0` defaults):**
  - `default_media_type = "print"` (instead of `laravel-rust-pdf`'s `screen` default).
  - `default_font = "DejaVu Sans"` (registering a bundled or system DejaVu Sans TrueType fallback font if present, otherwise falling back cleanly to sans-serif) rather than `laravel-rust-pdf`'s `serif` default.
  - Paper size from `EXPORT_PAGE_SIZE`: `"letter"` -> Letter; `"a4"` or any unknown value -> A4 (matching `app/Config/exports.php`, instead of `laravel-rust-pdf`'s `Letter` default).
  - User TrueType fonts in confined `storage/fonts/dompdf/*.ttf` are registered using BookStack's filename derivation (`PdfGenerator.php:107-118`: split on `-`, `Regular`/single part -> `normal`, CamelCase family split & lowercased, variation snake-cased).
- **HTML preparation & async-to-sync resource bridge:**
  - `ExportFormatter::htmlToPdf` first runs `contain_html` (inlining authorized BookStack local/S3 uploads as `data:` URIs under the requesting actor's `UserContext`, enforcing `local_secure_restricted`, and rewriting relative `<a href>` links to absolute `APP_URL`), replaces `<iframe>` elements with `<p><a href="...">...</a></p>` links (normalizing `//` -> `https://` while rejecting unsafe active schemes), and adds `open="open"` to `<details>`.
  - Because `laravel-rust-pdf-core::ResourceResolver::resolve` is **synchronous** while OxShelf's `SsrUrlValidator` and HTTP client are **async**, M4a executes a bounded async resource-preparation pass before entering `spawn_blocking` for PDF rendering:
    1. Scans remaining non-`data:` asset references (`<img src>`, `<link rel="stylesheet" href>`, CSS `url(...)`) in the prepared HTML.
    2. For local deployment assets under `public/`, loads only `O_NOFOLLOW`-confined paths within `public/` (rejecting `file://` escapes, traversal, and symlinks).
    3. For BookStack upload URLs not yet embedded, verifies `local_secure_restricted` authorization under the actor's `UserContext` and loads from storage.
    4. For external HTTP(S) URLs: **denied by default**. Only when `ALLOW_UNTRUSTED_SERVER_FETCHING=true` does OxShelf run a dedicated GET fetch validated per hop through DNS-pinned `SsrUrlValidator` (`ALLOWED_SSR_HOSTS`, RFC 6890 non-global IP rejection, connect/read timeouts, and per-resource & aggregate byte caps).
    5. Passes an in-memory `PreparedResourceResolver` containing **only** those pre-approved bytes to `laravel-rust-pdf` (all other URLs/paths return denied/not-found synchronously).
- **External PDF hook precedence & child-process boundary (`PdfGenerator::getActiveEngine`):**
  1. `EXPORT_PDF_COMMAND` (timeout `EXPORT_PDF_COMMAND_TIMEOUT`, default `15s`): parsed into executable + literal argv (rejecting NUL and shell metacharacters; spawned directly via `tokio::process::Command` without `sh -c`), substituting `{input_html_path}` and `{output_pdf_path}` with files in a `0700` per-invocation `TempDir`, enforcing timeout and maximum output size, and cleaning up on every exit path.
  2. `WKHTMLTOPDF`: project-root `<root>/wkhtmltopdf` overrides the `WKHTMLTOPDF` env path (matching `PdfGenerator.php:49-56`), active **only** when `ALLOW_UNTRUSTED_SERVER_FETCHING=true`, spawned directly via argv (`--print-media-type`, `--outline`, `--page-size <A4|Letter>`, input, output).
  3. Built-in `laravel-rust-pdf` engine otherwise.
  - **Child-process resource sanitization:** When `ALLOW_UNTRUSTED_SERVER_FETCHING=false` (default) and `EXPORT_PDF_COMMAND` is configured, OxShelf prepares and inlines all approved local assets (including stylesheet content, nested `@import` rules, and CSS `url(...)` dependencies) and strips or neutralizes any remaining unresolved `http://`, `https://`, `//`, `file://`, and uninlined `<link>` asset references before writing `{input_html_path}` so the external child process receives only self-contained prepared assets and cannot perform unintended network or local-file reads. When `ALLOW_UNTRUSTED_SERVER_FETCHING=true`, operators explicitly delegate external asset fetching for `EXPORT_PDF_COMMAND` / `WKHTMLTOPDF` to that executable.

### 2. Export entity visibility, drafts, and text formatting parity

- **Permissions:** All 15 web and 15 REST API export routes require `Permission::ContentExport` (plus `Permission::AccessApi` on `/api/*`) and entity `View` permission.
- **Draft & hidden-parent rules (matching BookStack `v26.09.3` exactly per root and format):**
  - Direct page exports (`/export/*` and `/api/pages/{id}/export/*`): resolve via visible-page query (`visible_page`), which **permits the actor's own draft** and denies other users' drafts (`404`).
  - Chapter HTML/PDF/Markdown/Plaintext exports: include `chapter.getVisiblePages()` (ordered `draft DESC, priority ASC`, permitting the actor's own visible drafts in that chapter).
  - Chapter ZIP exports: explicitly filter `draft = 0` (`ZipExportChapter.php:47`), excluding drafts.
  - Book HTML/PDF exports: use `BookContents::getTree(false, true)`, excluding drafts and preserving an individually visible page whose chapter is hidden as a standalone child of the book.
  - Book Markdown/Plaintext exports: walk `BookContents::getTree(false, true)` for top-level order, then call chapter export on each visible chapter (which re-queries `chapter.getVisiblePages()`, thereby including the actor's own visible drafts inside visible chapters while loose top-level book pages exclude drafts).
  - Book ZIP exports: walk direct visible chapters (`chapters()->visible()`) and direct visible non-draft loose pages (`directPages()->visible()->where('draft', false)`), omitting drafts and omitting pages whose parent chapter is hidden (`ZipExportBook.php:71`).
- **Exact text-format output (`ExportFormatter.php:248-345`):**
  - Page Markdown: always prepends `# <page name>\n\n`, using stored `page.markdown` verbatim as body when PHP-truthy (`!markdown.is_empty() && markdown != "0"`), else `laravel-rust-html-to-markdown` on `page.html`.
  - Chapter / Book Markdown: `# <name>\n\n` + optional converted HTML description followed by `\n\n` + each child's Markdown separated by `\n\n`, `trim()`med.
  - Page Plaintext: `<page name>\n\n<plain>` standalone, or `<page name>\n<plain>` when embedded inside a chapter or book export (`fromParent = true`).

### 3. Portable BookStack ZIP export & hardened ZIP import

- **ZIP Export (`ZipExportBuilder`):** Writes `data.json` (`exported_at`, `instance: {id, version}`, root `book`/`chapter`/`page`, nested chapters/pages/tags/cover/images/attachments, and `[[bsexport:<type>:<id>]]` placeholders) + `files/<ref>`, enforcing actor permissions and `local_secure_restricted`.
- **Import visibility & creation permission matrix (matching `ImportRepo.php:48-68` & `ZipImportRunner.php:296-361`):**
  - Every web and API import route requires `Permission::ContentImport` (plus `Permission::AccessApi` on `/api/*`).
  - Listing, reading, running, and deleting pending imports filter `created_by = actor.id` **unless** the actor has `Permission::SettingsManage`, in which case all pending imports are visible and actionable.
  - Execution checks the exact required creation grants before writing any entity:
    - Root `book`: requires `BookCreateAll`; if archive contains chapters, also requires `ChapterCreateAll`; if archive contains pages (top-level or in chapters), also requires `PageCreateAll || PageCreateOwn`.
    - Root `chapter` (with required visible parent `book`): requires `ChapterCreate` on the parent book; if archive contains pages, also requires `PageCreate` on that parent book.
    - Root `page` (with required visible parent `book` or `chapter`): requires `PageCreate` on that parent.
    - Any imported page image (`page.images` non-empty) requires `ImageCreateAll` (a book `cover` alone does not require `ImageCreateAll`, matching `ZipImportRunner.php:329`); any imported attachment requires `AttachmentCreateAll`.
- **Validation, lifecycle, and reference rewriting:**
  - Archive validation runs at upload AND again at run.
  - Optional internal `id` values are unique **per type** (`book`, `chapter`, `page`, `image`, `attachment`).
  - Cumulative file-size validation counts **every reference use** (including repeated references to the same archive member) up to `5 * FILE_UPLOAD_SIZE_LIMIT`, AND streaming extraction enforces actual decompressed byte counts via bounded `Read::take` (never trusting declared ZIP central-directory sizes), rejecting symlinks, path traversal, and oversized `data.json` (`<= FILE_UPLOAD_SIZE_LIMIT`) or member files (`<= FILE_UPLOAD_SIZE_LIMIT`).
  - Web run accepts `parent` (`"book:<id>"` / `"chapter:<id>"`); API run accepts `parent_type` (`book`|`chapter`) + `parent_id`; both ignore supplied parent fields when `import.type == "book"`.
  - On success: commit entities and rewritten references, delete the pending archive and `imports` row, record `import_delete`, then record `import_run`. On failure: roll back DB writes, remove newly stored media files, and leave the pending import intact for retry.
  - Reference rewriting (`ZipImportReferences.php:94-164`): `[[bsexport:book|chapter|page:<id>]]` -> new entity URL; `[[bsexport:attachment:<id>]]` -> new attachment URL (`getUrl(false)`); `[[bsexport:image:<id>]]` -> gallery `thumbs.display` (fallback image URL) or draw.io image URL; unresolved `[[bsexport:...]]` tokens remain unchanged across book/chapter `description_html` and the selected page body (Markdown if PHP-truthy, i.e., non-empty and `!= "0"`, else HTML). Numeric `drawio-diagram="<old>"` -> `drawio-diagram="<new>"` rewriting runs **only** on the selected page body (not book/chapter descriptions) and only for mapped `drawio` images.

### 4. Visual HTML revision diff via `laravel-rust-htmldiff`

- Once `laravel-rust-htmldiff 0.1` (`GIN-4922`) publishes on crates.io, `oxshelf-core::revisions::revision_diff` calls `laravel_rust_htmldiff::Diff::execute` (under bounded `Limits`) and passes the diff HTML through `laravel-rust-purifier`, matching `PageRevisionController.php:113-116`.

### 5. All 53 locales, `APP_AUTO_LANG_PUBLIC`, and editor JS translations

- Honor BookStack's existing **`APP_AUTO_LANG_PUBLIC`** (default `true`, matching `app/Config/app.php:120`).
- Guest auto-detection parses `Accept-Language` ordered by q-factor and canonicalizes each supplied tag once matching pinned Symfony `Request::getLanguages()` (e.g., `fr-FR` -> `fr_FR`, `es-AR` -> `es_AR`, `zh-CN` -> `zh_CN`, without synthesizing an unlisted primary-subtag fallback), selecting the first exact match in BookStack's 53-locale table (`LocaleManager::$localeMap`) or falling back to `APP_LANG` (default `en`). Thus with `APP_LANG=en`, `fr-FR` alone falls back to `en`, while `fr-FR, fr;q=0.8` selects `fr`.
- `ViewEngine` constructs `window.editor_translations` identically to `resources/views/form/editor-translations.blade.php`: iterating `lang/en/editor.json` keys and mapping each **English phrase** (`en[key]`) to the active locale's translated phrase (`lang[key] ?? en[key]`). RTL direction applies to `ar`, `fa`, `he`.

### 6. Visual Theme System, `ThemeViews`, `ViewBlockManager`, and `theme-migrate --preflight`

- **Module discovery (shared by runtime and preflight):** Scans `themes/<APP_THEME>/modules/` in sorted folder name order under `O_NOFOLLOW` confinement. Subfolders without `bookstack-module.json` are skipped; malformed or invalid manifests return a typed error.
- **Exact resource precedence (matching BookStack `v26.09.3`):**
  - **Views:** `themes/<APP_THEME>/` (theme root) > backwards-compatible `themes/<APP_THEME>/views/` (OxShelf M1 compatibility slot, if present) > loaded modules' `views/` in **reverse** folder order (later modules win collisions, matching `ThemeViews::registerViewPathsForTheme` prepending each module then the theme root) > base `resources/views/`. Tested against `oxblade`'s `BladeEngine::prepend_location` (`oxblade` `main` / `0.3.5`).
  - **Public files (`/theme/{theme}/{path}`):** theme root (`themes/<APP_THEME>/public/`) first, then the **first** matching module's `public/` in sorted folder order; returns `404` if neither matches (no base fallback).
  - **Icons:** theme root (`themes/<APP_THEME>/icons/`) first, then the **first** matching module's `icons/` in sorted folder order, then base `resources/icons/`.
  - **Translations (`oxshelf-lang`):** merge base `lang/` -> loaded modules' `lang/` in sorted folder order -> theme root `themes/<APP_THEME>/lang/`.
- **Theme public asset serving (`GET /theme/{theme}/{path}`):** Verifies `{theme}` matches active `APP_THEME`, normalizes and confines `{path}` under `O_NOFOLLOW`, resolves via theme-first / first-module order (returning `404` on miss), uses a dedicated **theme-asset MIME resolver** (preserving `text/css` for `.css`, `text/javascript` for `.js`, `application/json` for `.json`, and raster images as in BookStack `WebSafeMimeSniffer.php:16-60`, plus deliberate OxShelf theme-asset extensions for `.mjs` -> `text/javascript`, `.svg` -> `image/svg+xml`, and web fonts `.woff`/`.woff2`/`.ttf`/`.eot` — intentionally distinct from OxShelf's attachment sniffer which downgrades CSS/JS), and sets `X-Content-Type-Options: nosniff` + `Cache-Control: public, max-age=86400`.
- **`CustomHtmlHeadContentProvider`:**
  - `for_web()`: merges `app-custom-head` and loaded modules' `head/*.html`, and injects the per-request CSP `nonce="..."` onto **both `<script>` and `<style>` elements** (`HtmlNonceApplicator.php:27`).
  - `for_export()`: uses `app-custom-head` only (excluding module head fragments) and strips `<script>` and active elements.
- **Adjacent includes (`ThemeViews`) vs configurable layout blocks (`ViewBlockManager`):**
  - `ThemeViews`: declarative `render_before(target_view, local_view, priority)` and `render_after(target_view, local_view, priority)` registry (configurable via Rust API or confined `oxshelf-theme.json`), rendering adjacent views in ascending priority order around target includes.
  - `ViewBlockManager` & `ViewBlockPreferences`: supports BookStack's 8 layout locations (`home-default`, `home-non-default`, `shelves-index`, `shelves-show`, `books-index`, `books-show`, `chapters-show`, `pages-show`), default blocks per position (`left`, `center`, `right`, `unused`), per-user `view-layout#<location>` JSON preference persistence in `settings`, and the 3 layout routes (`GET /layouts/{location}`, `PUT /layouts/{location}`, `PUT /layouts/{location}/reset`).
- **CLI (`oxshelf theme-migrate --preflight [path]`):** Read-only static diagnostic tool using the exact runtime module-discovery rules, checking `.blade.php` vs `.blade.html`, `functions.php`, `@php` blocks, PHP `lang/**/*.php`, `bookstack-module.json`, and symlinks, emitting a text or `--json` compatibility report without modifying files.

## Staged Delivery Plan (explicit dependency order)

| Stage | Branch / PR | Dependencies | Scope |
| --- | --- | --- | --- |
| `M4-base` | `feat/gin-4909-m4-base` | `main` (`9a40196`) | ADR 0008, SPEC M4, threat-model T16–T18; M4 `OxShelfConfig` keys (`EXPORT_PAGE_SIZE`, `EXPORT_PDF_COMMAND`, `EXPORT_PDF_COMMAND_TIMEOUT`, `WKHTMLTOPDF`, `ALLOW_UNTRUSTED_SERVER_FETCHING`, `APP_AUTO_LANG_PUBLIC`); shared `CustomHtmlHeadContentProvider` (`for_web` with `<script>`+`<style>` nonces & `for_export`), `LocaleManager` (53 locales + `APP_AUTO_LANG_PUBLIC` + English-phrase editor map), shared portable ZIP data models (`ZipExportBook`/`Chapter`/`Page`/`Image`/`Attachment`/`Tag`), `laravel-rust-format-core 0.1.6` lock refresh |
| `M4a` | `feat/gin-4909-m4a-exports` | `M4-base` | `ExportFormatter`, `PdfGenerator` (`laravel-rust-pdf 0.1.0` with BookStack print/DejaVu/A4 defaults + async resource prep + external command hooks), `ZipExportBuilder`, migrated `exports/` templates, all 15 web + 15 REST API export routes + OpenAPI docs |
| `M4b` | `feat/gin-4909-m4b-zip-import-htmldiff` | `M4a` + published `laravel-rust-htmldiff 0.1` | `ImportRepo`, `ZipExportReader`, `ZipExportValidator`, `ZipImportRunner`, `ZipImportReferences`, import views, 5 web + 5 REST API import routes + OpenAPI docs, `laravel-rust-htmldiff 0.1` visual revision diff integration, end-to-end M4a-export -> M4b-import round-trip tests |
| `M4c` | `feat/gin-4909-m4c-locales-and-themes` | `M4-base` (final integration check after `M4b`) | All 53-locale verification & HTTP auto-detect/RTL/editor tests, Visual Theme System (module discovery, view/icon/public/lang precedence, `/theme/{theme}/{path}` theme MIME, `ThemeViews` adjacent includes, `ViewBlockManager` + `/layouts/{location}`, `oxblade` `prepend_location` tests), `oxshelf theme-migrate --preflight` CLI, plus cross-feature localized & themed M4a export verification |

## Consequences

- Shared M4 contracts (`CustomHtmlHeadContentProvider`, `LocaleManager`, ZIP schema models, M4 config) live in `M4-base`, eliminating hidden cross-stage dependencies between `M4a` and `M4c`.
- `M4b` stacks cleanly on `M4a` and published `laravel-rust-htmldiff 0.1`, proving real BookStack ZIP export -> import round-trips and real HTML revision diffs.
- Each stage gets an independent read-only `gpt-6.2-astra` BookStack `v26.09.3` parity review and full MySQL 8.4 GitHub CI pass before fast-forward merge.
