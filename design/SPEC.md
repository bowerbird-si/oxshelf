# OxShelf specification (M0–M2)

OxShelf is a self-hosted knowledge base on Laravel for Rust, porting [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf). M0 boots a new MySQL or MariaDB schema or recognizes a migrated BookStack database. M1 implements the unified wiki entity domain, BookStack's `joint_permissions` authorization model, drafts and revisions, `$2y$` authentication, roles, users, settings, recycle bin, `oxblade`-migrated core views with `oxblade-icons`, BookStack's stock vanilla TypeScript/JS and Sass assets, and the full core CRUD web flow. M2 adds all three BookStack v1 editors (Lexical WYSIWYG, legacy TinyMCE static bundle, CodeMirror 6 Markdown) plus draw.io, `laravel-rust-markdown` and `laravel-rust-html-to-markdown` conversion, `PageIncludeParser`, `CrossLinkParser` & `references`, `search_terms` full-text indexing and search query syntax, all 4 image storage modes (including `local_secure_restricted`), attachments with `WebSafeMimeSniffer` and HTTP `Range` streaming, comments with `@mentions`, tags, templates, sort rules, and BookStack's vanilla TypeScript AJAX routes.

## Application boundaries

| Crate | Responsibility | Entry point |
| --- | --- | --- |
| `oxshelf-core` | Map the supported BookStack environment, install and validate the baseline, and read typed rows | `OxShelfConfig::load(".env")`, `schema::migrate`, `Repository::book(42)` |
| `oxshelf-lang` | Resolve JSON translation catalogs with theme and locale fallbacks | `Catalogs::load("lang", None, "en")` |
| `oxshelf-cache` | Store opaque cache and session bytes with Laravel file naming and expiry | `FileCache::new("storage/framework/cache/data")` |
| `oxshelf-mail` | Construct messages and hand them to SMTP, array or logging transports | `MailConfig::from_env` |
| `oxshelf` | Assemble the adapters, migrate the database and serve the mounted wiki | `oxshelf migrate`, `oxshelf serve` |

Rust edition 2024 and Rust 1.99 are the workspace baseline. The kit still classifies the repository as `original` because its pinned version does not support `app-port`. The external oracle is pinned in the conformance directory.

## Database

The SQL is a snapshot of all 41 active tables after running the pinned source's 103 migration files. The generated DDL preserves column types, defaults, indexes, key order and foreign keys. MySQL omits the legacy literal text defaults that BookStack's non-strict MySQL migrations discard. MariaDB retains them. Text defaults to `utf8mb4_unicode_ci`, with `users.external_auth_id` using `utf8mb4_bin`. The optional literal `DB_TABLE_PREFIX` is validated before entering an identifier and applied to every table and FK constraint. All query values use SQL parameters.

The four entity types are `bookshelf`, `book`, `chapter` and `page`. Numeric IDs can overlap across types. The entity and container lookup keys are respectively `(id, type)` and `(entity_id, entity_type)`. Page data is keyed by `page_id`. Joint permissions use `(role_id, entity_type, entity_id)`. Entity queries exclude soft-deleted rows. Repositories return storage projections and do not implement authority or visibility checks.

A fresh namespace gets the schema, default roles and grants, guest and admin rows, a per-install `instance-id` and the upstream migration ledger. Seed accounts use reserved example addresses and unusable passwords, not BookStack's known defaults. A second boot leaves rows unchanged. An existing namespace must have all 41 tables and the exact migration names. This is a match check, not a drift audit or a cutover. Installation uses an advisory lock because MySQL-family DDL auto-commits. A failed partial installation is rejected on the next boot. Restore the original snapshot or recreate the disposable database to retry.

## Configuration and runtime

Process settings override `.env`. `APP_URL` defaults to `http://localhost`. Its optional path is both the URL generation base and the Laravel route mount. URL helpers take unescaped segments. Dot traversal segments and ambiguous mount patterns are rejected.

The locale defaults to English. Catalogs are loaded once using the JSON formats exported by OxBlade. Each locale checks the theme then the base catalogs, and resolution proceeds from specific locale to parent locale to English. Missing lines return the key. OxBlade supplies the placeholder and pluralization semantics.

The file cache uses SHA-1 key shards, the Laravel expiry header, and atomic replacement. Session filenames use Laravel's 40-character ID format. Writes refresh session lifetime. Values stay opaque, including PHP serialization where the caller supplies it. No shared legacy session or cookie compatibility is implied. Concurrent cache misses may both compute. Use an app-owned filesystem directory and coordinate session GC with writers when needed.

SMTP requires TLS even when the relay does not require credentials. By default, port 465 uses implicit TLS and other ports require STARTTLS. Use `MAIL_ENCRYPTION=smtps` for implicit TLS on any port or `starttls` to explicitly require STARTTLS. The `tls` and `ssl` aliases follow the port-specific defaults. `MAIL_ENCRYPTION=none` is allowed only for unauthenticated relays on `localhost`, `127.0.0.1`, or `::1`. M0 has no remote plaintext override. The application does not send at boot. Logging omits message content and recipient identifiers.

## M1: Core wiki domain, permissions, auth, and web views

### Entities, slugs, and permalinks

- Unified entity operations cover `bookshelf`, `book`, `chapter`, and `page` across `entities`, `entity_container_data`, `entity_page_data`, and `bookshelves_books`, honoring `DB_TABLE_PREFIX` and composite primary keys `(id, type)`.
- `SlugGenerator` derives URL slugs from entity or user names, falls back to a 5-character random hex string when slugification yields empty text, and appends `-<3 random alphanumeric chars>` on collision (scoped to `book_id` for chapters and pages, and globally within the entity type for shelves, books, and users).
- `SlugHistory` records previous `(sluggable_type, sluggable_id, slug, parent_slug)` rows whenever an entity's slug or parent book slug changes (including bulk child recording on book rename) and resolves historical slugs through `PermissionApplicator::restrict_entity_relation_query`, excluding soft-deleted entities and other users' drafts.
- `/link/{id}` resolves a visible, non-deleted page by numeric ID and redirects to its canonical URL under `<mount>/books/<book_slug>/page/<page_slug>` (or returns 404 when hidden or missing).
- Container HTML descriptions and page HTML are sanitized via `laravel-rust-purifier` when content filtering is enabled.

### Authorization (`JointPermissionBuilder` & `PermissionApplicator`)

- `Permission` models all BookStack role permissions and generic entity actions (`view`, `create`, `update`, `delete`).
- `PermissionStatus` encodes `ImplicitDeny = 0`, `ImplicitAllow = 1`, `ExplicitDeny = 2`, `ExplicitAllow = 3`.
- `EntityPermissionEvaluator` walks the entity chain `[page, chapter, book]` (or `[chapter, book]`, `[book]`, `[bookshelf]`), collects the closest role-specific overrides and fallback (`role_id = 0`) entries, stops walking upward as soon as a fallback entry is encountered, and resolves role overrides before fallback (`max(role)` -> `ExplicitAllow`/`ExplicitDeny`, else fallback -> `ImplicitAllow`/`ImplicitDeny`, else `None` to defer to role content permissions). System `admin` role always resolves to `ExplicitAllow`.
- `JointPermissionBuilder` rebuilds `joint_permissions` for all entities (`rebuild_for_all`), a single entity plus its related hierarchy (`rebuild_for_entity`, including trashed children on books/chapters), or a single role (`rebuild_for_role`).
- `PermissionApplicator` provides `check_ownable_user_access`, `check_user_has_entity_permission_on_any`, `restrict_entity_query`, `restrict_drafts_on_page_query`, `restrict_entity_relation_query`, and `restrict_page_relation_query` using `ONLY_FULL_GROUP_BY`-safe `MAX(status)` / `MAX(owner_id)` aggregation matching BookStack's `HAVING (MAX(status) IN (1, 3) OR (MAX(owner_id) = ? AND MAX(status) != 2))`. Accounts with zero roles fail closed across both direct checks and SQL visibility queries.
- All 35 scenarios in BookStack's `tests/Permissions/Scenarios/` (`EntityRolePermissionsTest` and `RoleContentPermissionsTest`) must match 100% between single-entity checks, SQL visibility queries, and pinned BookStack `v26.09.3`.

### Drafts and revisions

- New pages start as unpublished drafts (`draft = 1`, `revision_count = 0`, `owned_by = actor.id`), visible only to their current owner. Guests with create permission publish directly in one transaction without committing a shared draft.
- Publishing a draft sets `draft = 0`, `revision_count = 1`, assigns priority within its parent book/chapter, rebuilds permissions, and stores revision `1` (`type = 'version'`).
- Autosaving an edit on a published page upserts an `update_draft` row in `page_revisions` for `(page_id, created_by)`.
- Updating a published page increments `revision_count`, clears the user's `update_draft` rows for that page, and stores a new `version` revision when name, HTML, Markdown, or summary changed. Each stored version triggers a pass that prunes at most ten excess revision rows (including autosaves), ordered newest first by creation time and ID. `REVISION_LIMIT` defaults to 100, zero makes every row eligible for pruning, and `false` disables pruning. Non-empty Markdown is rendered before HTML purification and takes precedence over submitted HTML.
- Viewing revisions requires `revision-view-all`; restoring a revision creates a new version snapshot; deleting the active latest revision is rejected.

### Authentication, roles, users, settings, and recycle bin

- Standard authentication hashes and verifies `$2y$` bcrypt passwords, rejects unusable hashes (`!`) and login attempts for system accounts (`system_name = 'public'`), and supports registration, email confirmation tokens, password reset tokens, and user invitations when configured. New passwords require at least eight characters and at most 71 UTF-8 bytes with no NUL. Legacy verification accepts up to 72 bytes. `BCRYPT_ROUNDS` defaults to 12, and `AUTH_METHOD` must be `standard` for local registration.
- When `app-public` is enabled, unauthenticated visitors resolve to the `public` system user (`Public` role); otherwise protected routes redirect to `<mount>/login` with strict same-origin intended-URL checks.
- Invites can only be issued or redeemed for non-system accounts with an empty password or the `!` placeholder. Setting a password through user administration or password reset invalidates existing invites in the same transaction.
- Roles support full CRUD with protection against deleting built-in system roles (`admin`, `public`) or any role referenced by `registration-role` or `registration-default-role`. Registration uses `registration-role` first and falls back to `registration-default-role` when the first key is unset or empty. Updating the `admin` role preserves its five vital administrative grants (`users-manage`, `user-roles-manage`, `restrictions-manage-all`, `restrictions-manage-own`, `settings-manage`) while applying changes to remaining permissions; updating the `public` role applies the requested grant set; saving role permissions triggers `JointPermissionBuilder::rebuild_for_role`.
- Users support full CRUD with unique email/slug checks, role assignment, protection against deleting the `public` user or the sole admin, and optional ownership reassignment on deletion.
- `SettingsRepo` reads and writes application (`app-*`, `registration-*`) and per-user (`user:<id>:*`) keys in `settings` with BookStack's string/boolean/integer/array encoding and defaults.
- `TrashCan` soft-deletes shelves, books, chapters, and pages (guarding active custom `app-homepage` pages, writing `deletions` records, cascading `deleted_at` to children), restores deletions (refusing to restore a child whose parent is still trashed, restoring children, removing child `deletions` rows, rebuilding `joint_permissions`), and permanently destroys entities transactionally across all related tables.

### Views, icons, assets, and HTTP routes

- Core BookStack views migrate via `oxblade` (`oxblade-cli`) to `.blade.html`, rendered with `oxblade` / `oxblade-laravel`, `oxshelf-lang` catalogs, and `oxblade-icons` over BookStack's SVGs.
- `WebApp` and `web_router` mount BookStack's wiki, auth and administration routes at the `APP_URL` path. The lightweight `application(&config)` builder remains available for liveness-only embedding.
- Front-end assets serve BookStack's unmodified vanilla TypeScript/JS and Sass build (`public/dist/`) through the confined deployment loader. The dynamic surface emits a per-request CSP nonce and uses `HttpOnly`, `SameSite=Lax` sessions with constant-time CSRF checks before `_method` overrides.
- File sessions are scoped to one server process and refreshed on use. Credential changes rotate the browser's session and delete the previous file. Use HTTPS in deployment so the cookie is secure. Setting `SESSION_SECURE_COOKIE=true` also forces a secure cookie.

## M2: Editors, Markdown, media storage, search, and vanilla TS interactive routes

### Common M2 HTTP & domain base (`M2-base`)

Before M2a/M2b/M2c branch in parallel, a shared foundation lands in `oxshelf` and `oxshelf-core`:
- **Request parser upgrades (`crates/oxshelf/src/web/mod.rs`):** Preserve existing constant-time CSRF verification before `_method` overrides while adding:
  - Bounded streaming `multipart/form-data` parsing with named file parts spooled to anonymous request-owned files. `FILE_UPLOAD_SIZE_LIMIT` sets the total file budget per request in MiB (default 50), separate from the 4 MiB form budget. Over-limit requests return 413.
  - Typed JSON array/object request body parsing (preserving structured arrays such as `order` in `PUT /attachments/sort/page/{pageId}` and JSON payloads in sort/comment/AJAX routes).
  - Repeated query parameter parsing (`types[]`, `exact[]`, `tags[]`, `filters[...]`) for advanced search forms.
- **Modular route dispatch and transaction-scoped domain hooks:** Reserve clean sub-router slots and dedicated modules/test files (`search`, `references`, `collaboration`, `sorting`, `media`, `attachments`, `editors`) plus transaction-scoped lifecycle hook points (entity/tag search reindexing, entity rename/move reference rewrites) so M2a, M2b, and M2c build independently against `M2-base` and merge cleanly in any order.
- **Verified legacy TinyMCE bundle (`public/libs/tinymce/`):** Copy BookStack `v26.09.3`'s unmodified **62** TinyMCE files (including license) into `public/libs/tinymce/`, extend `scripts/verify-assets.sh` to verify the exact relative path set and byte contents of all 62 files, and extend the confined static route under `<mount>/libs/tinymce/...` (verified for editor script, theme, model, skin, and plugin).

### Search indexing and query execution (`search_terms` — M2a)

- `SearchIndex` tokenizes entity names, HTML/text bodies, descriptions, and tags using BookStack's hard delimiters (` \n\t.-,!?:;()[]{}<>`'"«»`) and soft delimiters (`.-`, indexing both compound tokens and split sub-tokens) with exact upstream weights:
  - Name weight `40 * searchFactor` (container factor `1.2` for books/chapters/shelves), heading weights `h1=10`, `h2=5`, `h3=4`, `h4=3`, `h5=2`, `h6=1.5`, tag name weight `3`, tag value weight `5`, term-frequency scoring, and prefix-rarity scoring.
  - Updates `search_terms` transactionally on entity create/update/restore/tag-change, deletes rows on soft-delete/destroy, and provides a backfill operation for content created before M2.
- `SearchOptions` parses both string queries (`term`) and advanced search form inputs (`search`, `types[]`, `filters[...]`, `exact[]`, `tags[]`, `extras`) with exact upstream per-category limits:
  - Signed-in limits: `10` terms, `4` exacts, `8` tags, `10` filters.
  - Guest limits: `5` terms, `2` exacts, `4` tags, `5` filters.
  - Supports negated quotes/tags/filters, escaping, tag comparison operators (`=`, `!=`, `>`, `<`, `>=`, `<=`, `like`), and pinned upstream filters (`type`, `in_name`, `in_title`, `in_body`, `is_template`, `is_restricted`, `viewed_by_me`, `not_viewed_by_me`, `created_by`, `updated_by`, `owned_by`, `created_after`, `created_before`, `updated_after`, `updated_before`, `sort_by` including `sort_by:last_commented`). Book/chapter scoping uses the dedicated routes `/search/book/{bookId}` and `/search/chapter/{bookId}` (BookStack `v26.09.3` has no `in_book`/`in_chapter`/`in_shelf` filter tokens).
- `SearchRunner` filters every query through M1's `PermissionApplicator::restrict_entity_sql` and `restrict_drafts_sql`, returning ranked paginated results with contextual match excerpts (`SearchResultsFormatter`).
- Routes & AJAX contracts:
  - `GET /search` (full search page), `GET /search/book/{bookId}` (HTML results fragment), `GET /search/chapter/{bookId}` (HTML results fragment), `GET /search/entity/siblings` (HTML), `GET /search/entity-selector` (HTML), `GET /search/entity-selector-templates` (HTML), `GET /search/suggest` (HTML suggestions).

### `PageIncludeParser` and `CrossLinkParser` (`references` — M2a)

- `PageIncludeParser` resolves BookStack include tags (`{{@123}}` and `{{@123#bkmrk-section}}`) in rendered page HTML:
  - Runs up to **3 passes** matching `PageContent.php:314`.
  - Section includes (`#id`) retain the outer element when the matched tag is `table`, `ul`, `ol`, or `pre`; for all other tags, extract the matched element's children (`PageIncludeContent.php:22`).
  - Handles missing sections, nested inline wrappers, repeated independent includes of the same target page (scoping any cycle guard to active ancestry so a second independent inclusion is never suppressed!), duplicate-ID repair, and blanking include tags during plain-text generation.
  - Checks `PermissionApplicator` `View` permission on every included target page (excluding drafts and unreadable pages without leaking existence).
- `CrossLinkParser` + `ReferenceStore` / `ReferenceUpdater`:
  - Default parser scans `a[href]` and registers **entity and page-permalink (`/link/{id}`) resolvers only** (`CrossLinkParser::createWithEntityResolvers`; media resolvers stay in their consuming M2c/M4 feature).
  - Deduplicates and replaces outgoing entity references in `references` (`from_id`, `from_type`, `to_id`, `to_type`), filters incoming backlinks by source visibility, rewrites internal links across HTML and Markdown (creating revisions as appropriate) on entity/book renames (including child links when a book is renamed) and remaps internal links during copy.
  - Routes: `GET /shelves/{slug}/references`, `GET /books/{slug}/references`, `GET /books/{bookSlug}/chapter/{chapterSlug}/references`, `GET /books/{bookSlug}/page/{pageSlug}/references`, and `POST /settings/maintenance/regenerate-references` (requiring `settings-manage`).

### Comments (`@mentions`), tags, templates, sort rules, favourites, watches, and preferences (M2b)

- **Tags (`TagRepo`)**: Replace-on-save per entity (`tags` table), removing entries with blank names and trimming values; `GET /tags` (permission-filtered), `GET /ajax/tags/suggest/names` and `GET /ajax/tags/suggest/values` returning permission-filtered JSON string arrays with upstream prefix + popularity ordering.
- **Templates (`PageTemplateController`)**: `GET /templates` returns paginated HTML (10 per page, ordered by name, filtered by view permission); `GET /templates/{templateId}` returns JSON `{html, markdown}` and `404` for hidden pages or visible non-template pages.
- **Sort rules & book sorting (`SortRule`, `SortRuleOperation`, `BookSorter`)**:
  - Exact 10 `SortRuleOperation` values: `name_asc`, `name_desc`, `name_numeric_asc`, `name_numeric_desc`, `created_date_asc`, `created_date_desc`, `updated_date_asc`, `updated_date_desc`, `chapters_first`, `chapters_last`, stored as comma-separated `sequence` on `sort_rules`.
  - Plain name sorts group fully numeric names and compare other transliterated names lexically. This avoids cycles in BookStack's mixed PHP comparison. Numeric name sorts continue to compare leading unsigned decimal numbers.
  - Admin routes: `GET /settings/sorting`, `GET /settings/sorting/rules/new`, `POST /settings/sorting/rules`, `GET /settings/sorting/rules/{id}`, `PUT /settings/sorting/rules/{id}`, `DELETE /settings/sorting/rules/{id}`, plus `sort-tree` / `auto-sort` execution.
  - Manual sorting (`GET /books/{bookSlug}/sort`, `GET /books/{slug}/sort-item`, `PUT /books/{bookSlug}/sort`): processes chapters first, verifies destination chapter belongs to target book, checks `Update` on the item and both old/new parents plus `Delete` on item and `Create` on destination when reparenting across books, skips impermissible entries without aborting valid moves, and rebuilds `joint_permissions` for every involved book in the transaction. Duplicate map keys reject the whole request. A cross-book chapter move requires permission for all descendant pages before moving any of them. Restoring a page revision reapplies the assigned book rule.
- **Comments & `@mentions` (`CommentRepo`, `CommentTree`, `MentionParser`)**:
  - Allocates `max(local_id) + 1` per commentable entity under transaction/concurrency control; resolves `parent_id` as a `local_id` on the same entity (normalizing unknown parent to `NULL`); rejects comments on draft pages; validates `content_ref`; sanitizes HTML via `laravel-rust-purifier`.
  - Only root comments (`parent_id IS NULL`) can be archived/unarchived, requiring either `comment-update` (own/all) or `comment-delete` (own/all).
  - Exact AJAX responses: `POST /comment/{pageId}` and `PUT /comment/{id}/{archive,unarchive}` return rendered comment branch HTML; `PUT /comment/{id}` returns single comment HTML; `DELETE /comment/{id}` returns JSON message.
  - `MentionParser` extracts positive unique user IDs from mention anchors, writes existing `mention_history` columns (`mentionable_type`, `mentionable_id`, `from_user_id`, `to_user_id`), deduplicates on edits, checks recipient permission/visibility/notification preferences, and excludes self-mentions. `GET /search/users/mention` and `GET /search/users/select` return HTML suggestions without exposing emails.
- **Favourites, watches, and preferences**:
  - Persist favourites in polymorphic `favourites` (`GET /favourites`, `POST /favourites/add`, `POST /favourites/remove`) and watch levels in polymorphic `watches` (`PUT /watching/update`, requiring signed-in actor, `ReceiveNotifications`, and visible target).
  - User preferences persist via `SettingsRepo` (`user:<id>:*`) at `PATCH /preferences/change-view/{type}`, `PATCH /preferences/change-sort/{type}`, `PATCH /preferences/change-expansion/{type}`, `PATCH /preferences/toggle-dark-mode`, and `PATCH /preferences/update-code-language-favourite`.

### Media storage, images, draw.io, and attachments (M2c)

- **Image storage modes (`STORAGE_TYPE`, `STORAGE_IMAGE_TYPE`, `STORAGE_ATTACHMENT_TYPE` fallback)**:
  1. `local` (`public/uploads/images/...`)
  2. `local_secure` (`storage/uploads/images/...`, served via `GET /uploads/images/{path}` with guest access governed by `app-public`)
  3. `local_secure_restricted` (`storage/uploads/images/...`, resolving thumbnail paths back to their original `images` row and enforcing the exact BookStack authorization matrix:
     - `gallery` / `drawio` -> visible `page` (`uploaded_to`)
     - `cover_book` -> visible `book` (`uploaded_to`)
     - `cover_bookshelf` -> visible `bookshelf` (`uploaded_to`)
     - `user` / `system` -> no owning-entity check (`system` logos remain on the public disk even in secure modes)
     - unknown types or missing `images` rows -> `404`!)
  4. `s3` -> working S3-compatible SigV4 HTTP object storage backend for images and attachments (`STORAGE_S3_*` config, `STORAGE_ATTACHMENT_TYPE` fallback, exact BookStack object-key mapping, verified against a local HTTP S3 mock server in integration tests).
- **Image processing (`laravel-rust-image`) & routes**:
  - Uses published `laravel-rust-image` for decoding, validation, and thumbnail generation/rebuilding; uploads require `image-create-all` plus `Update` on the target page (`uploaded_to`); update/delete enforce `image-update-own/all` and `image-delete-own/all`; routes: `GET /uploads/images/{path}`, `GET /images/gallery`, `POST /images/gallery`, `GET /images/drawio`, `GET /images/drawio/base64/{id}` (JSON `{content}`), `POST /images/drawio`, `GET /images/edit/{id}`, `PUT /images/{id}`, `PUT /images/{id}/file`, `PUT /images/{id}/rebuild-thumbnails`, `DELETE /images/{id}`.
- **Attachments (`AttachmentService`, `WebSafeMimeSniffer`, RFC 9110 `Range`)**:
  - Permissions checked per action (`attachment-create-all` + page update for upload/link, `attachment-update-own/all` + page update for edit/sort, `attachment-delete-own/all` for delete, page `View` for download).
  - External links reject unsafe schemes (`javascript:`, `vbscript:`, `data:`, `file:`) and redirect cleanly on `GET /attachments/{id}`.
  - File downloads sniff MIME from the **file prefix** (even when serving a later byte range!) through BookStack's `WebSafeMimeSniffer` allowlist, emit `X-Content-Type-Options: nosniff`, `Content-Disposition` (RFC 5987 encoded filename, `attachment` unless `?open=true` on a safe inline MIME; any stricter handling of downgraded text is documented explicitly), `Accept-Ranges: bytes`, full single-range support (including suffix/open-ended ranges, `If-Range`, `206 Partial Content`, `416 Range Not Satisfiable` with `Content-Range: bytes */size`), and bodyless `HEAD`.
  - Routes: `GET|HEAD /attachments/{id}`, `POST /attachments/upload`, `POST /attachments/upload/{id}`, `POST /attachments/link`, `GET /attachments/edit/{id}`, `PUT /attachments/{id}`, `GET /attachments/get/page/{pageId}`, `PUT /attachments/sort/page/{pageId}`, `DELETE /attachments/{id}`.

### Editors, Markdown conversion, and M2 cross-feature integration (M2d)

- **All 3 BookStack v1 editors + draw.io**:
  1. `wysiwyg2024` (Lexical WYSIWYG — stock BookStack bundle)
  2. `wysiwyg` (legacy TinyMCE — verified 62-file `public/libs/tinymce/` bundle served under `<mount>/libs/tinymce/...`)
  3. `markdown` (CodeMirror 6 Markdown — stock BookStack bundle)
  Plus draw.io diagram integration (`DRAWIO` setting) and `GET /help/tinymce`, `GET /help/wysiwyg`, `DELETE /page-revisions/user-drafts/{pageId}`.
- **Editor switching (`PageEditorData`)**: Stock toolbar requests `?editor=markdown-clean` or `?editor=markdown-stable` (plus `wysiwyg` / `wysiwyg2024`). Overriding the active editor requires `EditorChange` permission. Only `markdown-clean` triggers HTML-to-Markdown conversion on HTML-only content; `markdown-stable` preserves existing HTML cleanly.
- **Published Markdown crates**:
  - `laravel-rust-markdown = "0.1"` configured with `html_input = Allow`, `CommonMarkCore`, `Table`, `TaskList`, BookStack's `<s>` strikethrough renderer, and priority-10 `ListItem` renderer adding `class="task-list-item"` only when a list item's first child paragraph begins with a task marker, followed by `laravel-rust-purifier`.
  - `laravel-rust-html-to-markdown = "0.1"` configured with BookStack's exact options and 5 custom converters (`CheckboxConverter`, `CustomDivConverter`, `CustomImageConverter`, `CustomParagraphConverter`, `SpacedTagFallbackConverter`) + `<pre>` attribute preprocessing.
- **Compatibility & cross-feature verification**: Verify M1 AJAX endpoints (`/ajax/page/{id}`, `/ajax/page/{id}/save-draft`, `DELETE /ajax/page/{id}`, `/permissions/form-row/{entityType}/{roleId}`), entity copy/convert flows, revision `changes` diff view, and cross-feature M2a+M2b+M2c integration (tag writes updating `search_terms`, manual book sorting updating `references`, media inside rendered/converted pages) on live MariaDB/MySQL.

## Deferred work

M3–M6 add the REST API, webhooks, PDF/ZIP exports, visual themes, enterprise SSO/MFA, and MCP server. M7–M8 add the upgrade CLI, sequential BookStack rehearsal, full security audit, and release packaging.
