# OxShelf specification (M0–M8)

OxShelf is a self-hosted knowledge base on Laravel for Rust, porting [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf). M0 boots a new MySQL or MariaDB schema or recognizes a migrated BookStack database. M1 implements the unified wiki entity domain, BookStack's `joint_permissions` authorization model, drafts and revisions, `$2y$` authentication, roles, users, settings, recycle bin, `oxblade`-migrated core views with `oxblade-icons`, BookStack's stock vanilla TypeScript/JS and Sass assets, and the full core CRUD web flow. M2 adds all three BookStack v1 editors (Lexical WYSIWYG, legacy TinyMCE static bundle, CodeMirror 6 Markdown) plus draw.io, `laravel-rust-markdown` and `laravel-rust-html-to-markdown` conversion, `PageIncludeParser`, `CrossLinkParser` & `references`, `search_terms` full-text indexing and search query syntax, all 4 image storage modes (including `local_secure_restricted`), attachments with `WebSafeMimeSniffer` and HTTP `Range` streaming, comments with `@mentions`, tags, templates, sort rules, and BookStack's vanilla TypeScript AJAX routes. M3 adds all 60 non-export/non-import `/api/*` REST API endpoints with exact session-over-token (GET-only) authentication precedence, `ListingResponseBuilder`, `/api/docs` & `/api/docs.json`, API token management, audit log with `IP_ADDRESS_PRECISION` masking, webhooks with DNS-pinned `SsrUrlValidator`, and inherited watches, comment `@mentions`, and queued SMTP/Sendmail notifications. M4 adds HTML/Markdown/Plaintext/PDF/ZIP exports (web and REST API, backed by `laravel-rust-pdf` plus optional external PDF hooks), hardened BookStack ZIP import (web and REST API), visual revision HTML diffs via `laravel-rust-htmldiff`, all 53 locales with `Accept-Language` auto-detection, the Visual Theme System with `ViewBlock` layout slots and `/theme/{theme}/{path}` assets, and `oxshelf theme-migrate --preflight`. M5 adds enterprise SSO and MFA: TOTP and backup-code MFA with role enforcement, OIDC, the 10 BookStack Socialite drivers, LDAP and SAML2, all through one login gate and the `GroupSyncService` role mapping. M6 adds the OAuth 2.1 MCP server (`POST /mcp`) with `access-mcp`, explicit read/write/delete scopes, BookStack permission parity, optimistic `revision_count` conflict checks, and tamper-proof revision/activity client attribution. M7 adds all 16 `bookstack:*` maintenance commands, `oxshelf:migrate-from-bookstack` (MySQL/MariaDB in v1), BookStack-parity `/status`, `/robots.txt`, `/manifest.json`, `/opensearch.xml`, and `/licenses`, a realistic sequential PHP BookStack → OxShelf upgrade rehearsal, 11 parser fuzz targets with committed corpora, and an independent Codex `gpt-6.2-astra` (`xhigh`) security audit. M8 adds `kind = "app-port"` packaging (`kit-v0.3.10`), self-contained single-binary runtime asset bundling, multi-platform OCI Docker packaging (`Dockerfile`), built-in OpenTelemetry configuration via `laravel-rust`, explicit `DB_SSL_MODE`/`DB_SSL_CA` (`MYSQL_ATTR_SSL_CA`) database TLS verification, complete operator documentation and migration/upstream guides, and the `v0.1.0` crates.io/GitHub/GHCR release.

**Roadmap status:** M0–M7 are complete. M8 (`GIN-4913`, ADR 0012) delivers single-binary/OCI packaging, OpenTelemetry configuration, documentation, and the `v0.1.0` release.

## Application boundaries

| Crate | Responsibility | Entry point |
| --- | --- | --- |
| `oxshelf-core` | Map the supported BookStack environment, install and validate the baseline, and read typed rows | `OxShelfConfig::load(".env")`, `schema::migrate`, `Repository::book(42)` |
| `oxshelf-lang` | Resolve JSON translation catalogs with theme and locale fallbacks | `Catalogs::load("lang", None, "en")` |
| `oxshelf-cache` | Store opaque cache and session bytes with Laravel file naming and expiry | `FileCache::new("storage/framework/cache/data")` |
| `oxshelf-mail` | Construct messages and hand them to SMTP, array or logging transports | `MailConfig::from_env` |
| `oxshelf` | Assemble the adapters, migrate the database and serve the mounted wiki | `oxshelf migrate`, `oxshelf serve` |

Rust edition 2024 and Rust 1.99 are the workspace baseline. `kit.toml` classifies the repository as `kind = "app-port"` (`kit-v0.3.10`), with the upstream BookStack `v26.09.3` contract in `parity.toml` and the external oracle in `conformance/bookstack/`.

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
- Updating a published page increments `revision_count`, clears the user's `update_draft` rows for that page, and stores a new `version` revision when name, HTML, Markdown, or summary changed. Each stored version triggers a pass that prunes at most ten excess published version rows (excluding private drafts), ordered newest first by creation time and ID. `REVISION_LIMIT` defaults to 100, zero makes every published version eligible for pruning, and `false` disables pruning. Non-empty Markdown is rendered before HTML purification and takes precedence over submitted HTML.
- Viewing revisions requires `revision-view-all`; restoring a revision creates a new version snapshot; deleting the active latest revision is rejected.

### Authentication, roles, users, settings, and recycle bin

- Standard authentication hashes and verifies `$2y$` bcrypt passwords, rejects unusable hashes (`!`) and login attempts for system accounts (`system_name = 'public'`), and supports registration, email confirmation tokens, password reset tokens, and user invitations when configured. New passwords require at least eight Unicode characters and at most 71 UTF-8 bytes with no NUL. Legacy verification accepts up to 72 bytes. `BCRYPT_ROUNDS` defaults to 12, and `AUTH_METHOD` must be `standard` for local registration.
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

## M3: Core REST API, webhooks, audit log, and queued notifications

### API authentication, rate limiting, listing, and errors (`M3-base`)

- **Authentication precedence (`StartSessionIfCookieExists` + `ApiAuthenticate` + `ApiTokenGuard`):**
  - If the incoming `/api/*` request carries the configured session cookie (`SESSION_COOKIE_NAME`, default `oxshelf_session`), cookie/session authentication takes precedence over any `Authorization` header. Duplicate cookies with that name (whether valid or malformed) are rejected as ambiguous. The session user must have `Permission::AccessApi` and app access (`403` otherwise), only `GET` requests are permitted over cookie authentication (`403` `api_cookie_auth_only_get` for all non-`GET` methods before any `_method` override), and successful cookie-authenticated requests refresh an existing session's lifetime under the session lock without recreating destroyed sessions.
  - Without a session cookie, `ApiTokenGuard` strictly parses `Authorization: Token <token_id>:<secret>` (extra colons are rejected as malformed, intentionally stricter than PHP `explode`), evaluates `expires_at <= today` in `APP_TIMEZONE` (default `UTC`), rejects `public` system-user tokens even if migrated rows exist, bounds pending bcrypt verification admission independently of per-user rate limits (`429`/`503` when saturated), and returns `401` (missing, malformed, unknown `token_id`, bcrypt mismatch, awaiting email confirmation) or `403` (`expires_at <= today`, missing `Permission::AccessApi`, or `public` system user). Token-authenticated form and multipart `POST` requests support BookStack's `_method` override (`PUT`, `PATCH`, `DELETE`).
- **Rate limiting & error envelope:**
  - `API_REQUESTS_PER_MIN` (default `180`) enforces per-authenticated-user sliding-window throttling on `/api/*`, returning `429 Too Many Requests` with `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and `Retry-After`.
  - Every `/api/*` error returns BookStack's JSON envelope `{"error": {"code": <status>, "message": <text>}}` (including `"validation": {...}` on `422` validation failures).
- **`ListingResponseBuilder` (`oxshelf-core::listing`):**
  - Parses `count` (default `API_DEFAULT_ITEM_COUNT=100`, clamped to `1..=API_MAX_ITEM_COUNT` with default max `500`), `offset` (min `0`) — accepting finite numeric strings truncated toward zero like PHP integer coercion — trims `sort` and `filter` values, parses `sort` (`+field`/`-field`/`field`, validated against endpoint fields, falling back to the first field while preserving descending direction if `-` was supplied), and `filter[field:op]=value` supporting BookStack's exact 7 operators (`eq`, `ne`, `gt`, `lt`, `gte`, `lte`, `like`; unknown fields ignored, unknown operators defaulting to `eq`). Returns `{"data": [...], "total": <filtered_count>}`.
- **Mail Sendmail transport (`oxshelf-mail`):**
  - Adds `MAIL_DRIVER=sendmail` / `MAIL_MAILER=sendmail` honoring `MAIL_SENDMAIL_COMMAND` (default `/usr/sbin/sendmail -bs`), executing the configured binary directly via argv without shell interpolation.

### Core REST API endpoints (`M3a` & `M3b`)

- **Content & collaboration endpoints (`M3a` — 37 routes):**
  - `/api/shelves` (`GET`, `POST`), `/api/shelves/{id}` (`GET`, `PUT`, `DELETE`) — cover upload, `books[]` membership sync, `tags[]`, BookStack JSON shape.
  - `/api/books` (`GET`, `POST`), `/api/books/{id}` (`GET`, `PUT`, `DELETE`) — cover upload, `default_template_id`, `tags[]`, nested `contents` tree on read.
  - `/api/chapters` (`GET`, `POST`), `/api/chapters/{id}` (`GET`, `PUT`, `DELETE`) — `book_id`, `priority`, `default_template_id`, `tags[]`, nested `pages` on read.
  - `/api/pages` (`GET`, `POST`), `/api/pages/{id}` (`GET`, `PUT`, `DELETE`) — `book_id`/`chapter_id`, `html`/`markdown`, `priority`, `tags[]`, `raw_html`, BookStack JSON shape.
  - `/api/attachments` (`GET`, `POST`), `/api/attachments/{id}` (`GET`, `PUT`, `DELETE`) — file upload or external link, base64 `content` on file read.
  - `/api/image-gallery` (`GET`, `POST`), `/api/image-gallery/url/data` (`GET`), `/api/image-gallery/{id}` (`GET`, `PUT`, `DELETE`), `/api/image-gallery/{id}/data` (`GET`) — multipart image uploads (`type=gallery`), `thumbs`, and base64 `content`.
  - `/api/comments` (`GET`, `POST`), `/api/comments/{id}` (`GET`, `PUT`, `DELETE`) — `page_id`, `html`, `reply_to`, `content_ref`, `archived`.
- **Admin, search, docs, and API token management (`M3b` — 23 API routes + web UI):**
  - `/api/search`, `/api/search/book/{id}`, `/api/search/chapter/{id}` — permission-filtered results with `preview_html`.
  - `/api/tags/names`, `/api/tags/values-for-name` — permission-filtered tag listings.
  - `/api/content-permissions/{contentType}/{contentId}` (`GET`, `PUT`) — `owner_id`, `role_permissions`, `fallback_permissions`.
  - `/api/recycle-bin` (`GET`), `/api/recycle-bin/{deletionId}` (`PUT` restore, `DELETE` destroy).
  - `/api/roles` (`GET`, `POST`), `/api/roles/{id}` (`GET`, `PUT`, `DELETE`) — `permissions[]`, `users[]`, system-role guards.
  - `/api/users` (`GET`, `POST`), `/api/users/{id}` (`GET`, `PUT`, `DELETE`) — `roles[]`, `send_invite`, `external_auth_id`, non-admin privilege guards.
  - `/api/system` (`GET`) — `version`, `instance_id`, `app_name`, `app_logo`, `base_url`.
  - `/api/audit-log` (`GET`) — `ListingResponseBuilder` over `activities` (requiring `settings-manage` and `users-manage`).
  - `/api/docs.json` (`GET`), plus web `GET /api/docs` and `GET /api/docs/download` (`?format=html|json`, backed by migrated `resources/views/api-docs/` templates).
  - Web API token CRUD: `GET/POST /api-tokens/{userId}/create`, `GET/PUT/DELETE /api-tokens/{userId}/{tokenId}`, and `GET /api-tokens/{userId}/{tokenId}/delete` (flashing the raw secret once on creation; preventing non-admins from managing administrator or system-user tokens).

### Audit log, webhooks, watches, and queued notifications (`M3c`)

- **Audit log & views (`activities`, `views`):**
  - `ActivityType` models all BookStack activity event keys; `IpFormatter` masks IPv4 and IPv6 addresses according to `IP_ADDRESS_PRECISION` (`0..=4`, default `4`).
  - Mutations across web and REST API record `activities` with masked IP, `user_id`, `type`, `detail`, and `loggable_type`/`loggable_id` (clearing entity links to plain name details on entity deletion), and view reads update `views`.
  - Web `GET /settings/audit` (requiring `settings-manage` and `users-manage`) filters by `event`, `user`, `date_from`, `date_to`, and `ip`.
- **Webhooks & DNS-pinned `SsrUrlValidator`:**
  - Web CRUD (`settings-manage`): `GET /settings/webhooks`, `GET/POST /settings/webhooks/create`, `GET/PUT /settings/webhooks/{id}`, `GET/DELETE /settings/webhooks/{id}/delete` over `webhooks` and `webhook_tracked_events` (including `all` wildcard).
  - `WebhookFormatter` produces BookStack's exact JSON payload (`event`, `text`, `triggered_at`, `triggered_by`, `triggered_by_profile_url`, `webhook_id`, `webhook_name`, optional `url`, and `related_item` with `owned_by`/`created_by`/`updated_by` and `current_revision` for page create/update).
  - `SsrUrlValidator` enforces BookStack's `ALLOWED_SSR_HOSTS` pattern rules plus DNS resolution, internal/private/loopback/link-local/CGNAT/multicast/IPv4-mapped-IPv6 IP blocking (unless explicitly opted in via `OXSHELF_ALLOW_INTERNAL_SSR=true` or an explicit non-wildcard host/IP pattern), `resolve_to_addrs` socket pinning, and per-hop redirect revalidation.
  - Queued `DispatchWebhookJob` persists jobs in `jobs` / `failed_jobs`, executes POST deliveries with bounded timeouts and strict redirect preservation, and records `last_called_at`, `last_errored_at`, and `last_error`.
- **Watches, comment `@mentions`, and queued email notifications:**
  - `EntityWatchers` resolves effective watch level in `book -> chapter -> page` order where `0` (`ignore`) overrides parent watches, `2` watches updates, and `3` watches comments & updates.
  - `NotificationManager` dispatches all 4 BookStack handlers (`PageCreation`, `PageUpdate`, `CommentCreation`, `CommentMention`), enforcing `recipient.id != initiator.id`, `Permission::ReceiveNotifications`, recipient `View` access on the entity and every parent included in the path line, user notification preferences (`notifications_own_page_changes`, `notifications_own_page_comments`, `notifications_comment_mentions`), and `mention_history` deduplication.
  - Queued notification jobs deliver through `oxshelf-mail` (`smtp`, `sendmail`, `array`, `log`) via `jobs` / `failed_jobs`.
  - Web `GET /my-account/notifications` and `PUT /my-account/notifications` manage per-user notification preferences and display active watches.

## M4: Exports (PDF/ZIP/HTML/Markdown/Plaintext), ZIP import, visual diffs, 53 locales, and visual themes

### Shared M4 foundation (`M4-base`)

- **Configuration:** Adds `EXPORT_PAGE_SIZE` (`a4` default; `letter` or fallback `a4`), `EXPORT_PDF_COMMAND`, `EXPORT_PDF_COMMAND_TIMEOUT` (`15`s default), `WKHTMLTOPDF`, `ALLOW_UNTRUSTED_SERVER_FETCHING` (`false` default), and `APP_AUTO_LANG_PUBLIC` (`true` default, matching `app/Config/app.php:120`).
- **Shared services & types:** `CustomHtmlHeadContentProvider` (`for_web` injecting CSP nonces onto both `<script>` and `<style>` elements for `app-custom-head` + loaded module `head/*.html`; `for_export` stripping scripts from `app-custom-head` only), `LocaleManager` (53-locale map, `APP_AUTO_LANG_PUBLIC` `Accept-Language` resolution, RTL set `ar`/`fa`/`he`, English-phrase-to-localized `editor.json` map), and shared portable ZIP export/import model definitions.

### Exports (`M4a` — 15 web + 15 REST API routes)

- **Web routes** (`Permission::ContentExport` + entity `View`):
  - `GET /books/{bookSlug}/export/{html,pdf,markdown,plaintext,zip}`
  - `GET /books/{bookSlug}/chapter/{chapterSlug}/export/{html,pdf,markdown,plaintext,zip}`
  - `GET /books/{bookSlug}/page/{pageSlug}/export/{html,pdf,markdown,plaintext,zip}`
- **REST API routes** (`Permission::AccessApi` + `Permission::ContentExport` + entity `View`):
  - `GET /api/books/{id}/export/{html,pdf,markdown,plaintext,zip}`
  - `GET /api/chapters/{id}/export/{html,pdf,markdown,plaintext,zip}`
  - `GET /api/pages/{id}/export/{html,pdf,markdown,plaintext,zip}`
- **Draft and hidden-parent visibility:** Direct page exports use `visible_page` (permitting the actor's own draft and rejecting other users' drafts); chapter HTML/PDF/Markdown/Plaintext exports use `getVisiblePages()` (`draft DESC, priority ASC`); chapter ZIP exports explicitly exclude drafts (`draft = 0`); book HTML/PDF exports use `BookContents::getTree(false, true)` (excluding drafts and promoting individually visible pages under hidden chapters); book Markdown/Plaintext walk `BookContents::getTree(false, true)` and re-query each visible chapter via `getVisiblePages()` (including the actor's own visible drafts inside visible chapters); book ZIP walks direct visible chapters and direct visible non-draft loose pages (omitting drafts and omitting pages under hidden chapters).
- **Contained HTML (`ExportFormatter`):** Renders migrated `exports/{page,chapter,book}.blade.html` templates with the active user's locale, `PageIncludeParser` expansion, CSP meta tag (`cspContent`), `CustomHtmlHeadContentProvider::for_export()`, relative `<a href>` rewriting to absolute `APP_URL`, and base64 embedding of authorized local/S3 images enforcing `local_secure_restricted`.
- **Plaintext & Markdown:**
  - Page Markdown always prepends `# <page name>\n\n`, using stored `page.markdown` verbatim as body when PHP-truthy (`!markdown.is_empty() && markdown != "0"`) and `laravel-rust-html-to-markdown` otherwise; chapter/book Markdown converts HTML descriptions, appends children in order, and trims the result.
  - Page Plaintext emits `<name>\n\n<plain>` standalone and `<name>\n<plain>` when embedded inside a chapter or book export.
- **PDF (`PdfGenerator`):**
  - Default built-in renderer uses published `laravel-rust-pdf = "0.1"` explicitly configured with BookStack's defaults (`print` media type, `DejaVu Sans` default font, A4 / Letter from `EXPORT_PAGE_SIZE`, confined `storage/fonts/dompdf/*.ttf` family/face loading), converting `<iframe>` elements to paragraph links and opening `<details>`.
  - Runs a bounded async resource-preparation pass before synchronous `spawn_blocking` rendering: loads confined `public/` assets, authorizes BookStack upload URLs under `local_secure_restricted`, and fetches external HTTP(S) URLs only when `ALLOW_UNTRUSTED_SERVER_FETCHING=true` through DNS-pinned `SsrUrlValidator` with byte/time caps; passes only pre-approved bytes to `laravel-rust-pdf`'s synchronous `ResourceResolver`.
  - External hook precedence: `EXPORT_PDF_COMMAND` (direct argv without shell interpolation over `0700` temp files; when `ALLOW_UNTRUSTED_SERVER_FETCHING=false`, inlines approved local assets including stylesheet `@import`/`url(...)` dependencies and strips all unresolved remote/file/`<link>` asset references before writing `{input_html_path}`), then `WKHTMLTOPDF` (project-root `<root>/wkhtmltopdf` overrides env; enabled only when `ALLOW_UNTRUSTED_SERVER_FETCHING=true`, direct argv execution), then built-in `laravel-rust-pdf`.
- **ZIP Export (`ZipExportBuilder`):** Writes BookStack-compatible `data.json` (`exported_at`, `instance: {id, version}`, root `book`/`chapter`/`page` with nested items, tags, covers, images, attachments, and `[[bsexport:<type>:<id>]]` tokens) and `files/<ref>` entries, filtering every included child, image, and attachment through actor permissions and `local_secure_restricted`.

### ZIP import and visual revision diffs (`M4b` — 5 web + 5 REST API routes)

- **Web routes** (`Permission::ContentImport`): `GET /import`, `POST /import`, `GET /import/{id}`, `POST /import/{id}`, `DELETE /import/{id}` using migrated `exports/import*.blade.html` views.
- **REST API routes** (`Permission::AccessApi` + `Permission::ContentImport`): `GET /api/imports`, `POST /api/imports`, `GET /api/imports/{id}`, `POST /api/imports/{id}`, `DELETE /api/imports/{id}` (plus `/api/docs.json` updated with all 20 M4 export/import endpoints).
- **Visibility & creation permission matrix:** Pending imports are scoped to `created_by = actor.id` unless the actor has `Permission::SettingsManage` (which grants visibility and actions across all pending imports). Running an import enforces: root `book` -> `BookCreateAll` + (`ChapterCreateAll` if chapters present) + (`PageCreateAll || PageCreateOwn` if pages present); root `chapter` -> `ChapterCreate` (and `PageCreate` if pages present) on the visible parent book; root `page` -> `PageCreate` on the visible parent book/chapter; plus `ImageCreateAll` if `page.images` is non-empty (not triggered by a book `cover` alone) and `AttachmentCreateAll` if attachments are present.
- **Hardened ZIP validation, lifecycle, and reference rewriting (`ImportRepo`, `ZipExportReader`, `ZipExportValidator`, `ZipImportRunner`, `ZipImportReferences`):**
  - Validates archives at upload and again at run; optional internal `id` values are unique per entity/media type.
  - Counts cumulative declared file sizes across every reference use (including repeated references to one archive member) against `5 * FILE_UPLOAD_SIZE_LIMIT`, AND enforces actual streaming decompressed byte caps (`data.json <= FILE_UPLOAD_SIZE_LIMIT`, each member `<= FILE_UPLOAD_SIZE_LIMIT`, total extracted `<= 5 * FILE_UPLOAD_SIZE_LIMIT`), entry-count caps, symlink/path-traversal rejection, `WebSafeMimeSniffer`, `laravel-rust-image`, and `laravel-rust-purifier`.
  - Web run takes `parent` (`"book:<id>"`/`"chapter:<id>"`), API run takes `parent_type` + `parent_id`, and both ignore supplied parent fields for book imports.
  - Rewrites `[[bsexport:book|chapter|page:<id>]]` to new entity URLs, `[[bsexport:attachment:<id>]]` to attachment URLs, `[[bsexport:image:<id>]]` to gallery display-thumbnail or draw.io URLs, and leaves unresolved tokens unchanged across book/chapter descriptions and the selected page body (Markdown when PHP-truthy, else HTML). Rewrites numeric `drawio-diagram="..."` IDs **only** in the selected page body and only for mapped draw.io images.
  - On success: commits imported records, deletes the pending archive and `imports` row, records `import_delete`, then records `import_run`. On failure: rolls back DB writes, removes newly persisted media files, and preserves the pending import.
- **Visual revision diffs:** `GET /books/{bookSlug}/page/{pageSlug}/revisions/{revId}/changes` renders HTML diffs through published `laravel-rust-htmldiff = "0.1"` (bounded by `Limits`) followed by `laravel-rust-purifier` filtering.

### 53 locales, Visual Theme System, ViewBlocks, and `theme-migrate --preflight` (`M4c`)

- **53 locales & auto-detection:** All 53 BookStack `v26.09.3` catalogs in `lang/` load through `oxshelf-lang`; `APP_AUTO_LANG_PUBLIC=true` negotiates guest locale from `Accept-Language` by canonicalizing each supplied tag once (matching pinned Symfony `Request::getLanguages()`, without implicit primary-subtag fallback; `fr-FR` alone falls back to `APP_LANG`, while `fr-FR, fr;q=0.8` selects `fr`); `ViewEngine` emits `window.editor_translations` mapping English `editor.json` phrases to active-locale phrases and sets `html_lang` and `html_direction` (`rtl` for `ar`, `fa`, `he`).
- **Visual Theme System (`APP_THEME`):**
  - Discovers modules in `themes/<APP_THEME>/modules/` in sorted folder name order under `O_NOFOLLOW` confinement (skipping folders without `bookstack-module.json`; failing on malformed manifests).
  - Exact precedence: views (`themes/<APP_THEME>/` > compat `themes/<APP_THEME>/views/` > modules' `views/` in reverse folder order > base `resources/views/`, verified with `oxblade` `BladeEngine::prepend_location`); public files (`themes/<APP_THEME>/public/` > first matching module's `public/` > `404`); icons (`themes/<APP_THEME>/icons/` > first matching module's `icons/` > base `resources/icons/`); translations (base -> modules in folder order -> theme root).
  - `GET /theme/{theme}/{path}` serves confined files only when `{theme}` matches active `APP_THEME`, returning `404` if neither theme nor loaded modules contain the path, using a theme-asset MIME resolver (BookStack's `.css`/`.js`/`.json`/image MIME mappings plus explicit OxShelf extensions for `.mjs`, `.svg`, and web fonts `.woff`/`.woff2`/`.ttf`/`.eot`) with `X-Content-Type-Options: nosniff` and `Cache-Control: public, max-age=86400`.
  - `ThemeViews` (`render_before` / `render_after` priority-ordered adjacent includes) and `ViewBlockManager` / `ViewBlockPreferences` (all 8 BookStack layout locations, per-user `view-layout#<location>` preferences, and `GET /layouts/{location}`, `PUT /layouts/{location}`, `PUT /layouts/{location}/reset`).
- **CLI (`oxshelf theme-migrate --preflight [path]`):** Read-only static diagnostic command sharing runtime module discovery to inspect `.blade.php` vs `.blade.html`, `functions.php`, `@php` blocks, PHP `lang/**/*.php`, `bookstack-module.json`, and symlinks, emitting a text or `--json` compatibility report.

## M5: Enterprise SSO (OIDC, SAML2, LDAP, Socialite) and MFA

ADR 0009 records the decisions, the deliberate hardening and the staged PR split. This section is the contract.

### Shared M5 foundation (`M5-base`)

- **Login gate:** every identity source (standard, LDAP, OIDC, SAML2, Socialite) finishes in `LoginService::login(user, method)`.
  - It rejects the `public` system user.
  - If the account awaits email confirmation or needs MFA, it stores a partial login (`PendingLogin { user_id, method, started_at, credential_fingerprint }`, expiring after 3600 s) and redirects to `/register/confirm`, `/register/confirm/awaiting` or `/mfa/verify`.
  - Otherwise it rotates the session ID and CSRF token and records `auth_login` with detail `"<method>; <user>"`.
  - The session ID and CSRF token also rotate on **entry** to a partial login.
  - `reattempt_login_for` only completes for the pending user ID.
  - Session restore requires the MFA-verified marker whenever MFA is required at restore time, so a newly enforcing role re-challenges live sessions.
- **`CheckGuard` by `AUTH_METHOD`:**
  - `POST /login` is allowed for `standard` and `ldap`.
  - `POST /logout` is allowed for `standard`, `ldap` and `oidc`.
  - `/oidc/*` requires `oidc` and `/saml2/*` requires `saml2`.
  - On a mismatch, OxShelf flashes `errors.permission` and redirects to `/`.
  - Socialite routes are unguarded.
- **`AUTH_AUTO_INITIATE`:** `GET /login` renders `auth/login-initiate`, which auto-submits the CSRF-protected `POST /oidc/login` or `POST /saml2/login` form from a CSP-nonce script. This happens only when `AUTH_AUTO_INITIATE=true`, no Socialite driver is active, `AUTH_METHOD` is `oidc` or `saml2`, and the request lacks `?prevent_auto_init=true`. Logout returns `/login?prevent_auto_init=true` when auto-initiation is active, and `/` otherwise.
- **Configuration.** All secrets are redacted in `Debug`, and errors name keys only.
  - **Core:** `AUTH_METHOD` (`standard` by default, or `ldap`, `saml2`, `oidc`), `AUTH_AUTO_INITIATE` (`false`), and `APP_KEY` (`base64:` or raw 32 bytes; required for MFA and the SAML2 ACS handoff).
  - **LDAP:** `LDAP_SERVER`, `LDAP_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_GROUPS`, `LDAP_DN`, `LDAP_PASS`, `LDAP_BASE_DN`, `LDAP_USER_FILTER` (`(&(uid={user}))`), `LDAP_VERSION`, `LDAP_ID_ATTRIBUTE` (`uid`), `LDAP_EMAIL_ATTRIBUTE` (`mail`), `LDAP_DISPLAY_NAME_ATTRIBUTE` (`cn`, `|`-separated), `LDAP_FOLLOW_REFERRALS`, `LDAP_USER_TO_GROUPS`, `LDAP_GROUP_ATTRIBUTE` (`memberOf`), `LDAP_REMOVE_FROM_GROUPS`, `LDAP_TLS_INSECURE`, `LDAP_TLS_CA_CERT`, `LDAP_START_TLS` (default `true` on `ldap://`; plaintext `ldap://` rejected), `LDAP_THUMBNAIL_ATTRIBUTE`.
  - **SAML2:** `SAML2_NAME` (`SSO`), `SAML2_DUMP_USER_DETAILS`, `SAML2_EMAIL_ATTRIBUTE` (`email`), `SAML2_DISPLAY_NAME_ATTRIBUTES` (`username`, `|`-separated), `SAML2_EXTERNAL_ID_ATTRIBUTE`, `SAML2_USER_TO_GROUPS`, `SAML2_GROUP_ATTRIBUTE` (`group`), `SAML2_REMOVE_FROM_GROUPS`, `SAML2_AUTOLOAD_METADATA`, `SAML2_ONELOGIN_OVERRIDES` (typed allowlist), `SAML2_IDP_ENTITYID`, `SAML2_IDP_SSO`, `SAML2_IDP_SLO`, `SAML2_IDP_x509`, `SAML2_IDP_AUTHNCONTEXT` (`true`), `SAML2_SP_x509`, `SAML2_SP_x509_KEY`.
  - **OIDC:** `OIDC_NAME` (`SSO`), `OIDC_DUMP_USER_DETAILS`, `OIDC_DISPLAY_NAME_CLAIMS` (`name`), `OIDC_EXTERNAL_ID_CLAIM` (`sub`), `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, `OIDC_ISSUER` (`https://` only), `OIDC_ISSUER_DISCOVER`, `OIDC_PUBLIC_KEY` (`file://` path), `OIDC_AUTH_ENDPOINT`, `OIDC_TOKEN_ENDPOINT`, `OIDC_USERINFO_ENDPOINT`, `OIDC_END_SESSION_ENDPOINT` (`false`), `OIDC_ADDITIONAL_SCOPES`, `OIDC_FETCH_AVATAR`, `OIDC_USER_TO_GROUPS`, `OIDC_GROUPS_CLAIM` (`groups`, dot-path), `OIDC_REMOVE_FROM_GROUPS`.
  - **OxShelf addition:** `OIDC_ALLOWED_ALGS` (default `RS256`; opt-in `RS384`, `RS512`, `PS256`, `PS384`, `PS512`, `ES256`, `ES384`; `none` and `HS*` are rejected).
  - **Socialite:** `<P>_APP_ID`, `<P>_APP_SECRET`, `<P>_AUTO_REGISTER` and `<P>_AUTO_CONFIRM_EMAIL` for each `<P>` in `GOOGLE`, `GITHUB`, `FACEBOOK`, `SLACK`, `TWITTER`, `AZURE`, `OKTA`, `GITLAB`, `TWITCH`, `DISCORD`. Driver extras: `GOOGLE_SELECT_ACCOUNT`, `AZURE_TENANT`, `OKTA_BASE_URL`, `GITLAB_BASE_URI`. A driver is active when its ID, its secret and `APP_URL` are all PHP-truthy.
  - **Booleans** use the strict M0 parser (`true`/`(true)`/`1`, `false`/`(false)`/`0`). BookStack instead tests `*_AUTO_REGISTER` and `*_AUTO_CONFIRM_EMAIL` with `=== true` and `*_USER_TO_GROUPS` with `!== false`. ADR 0009 documents the difference.

### MFA storage and legacy migration contract (`M5-base`)

- **Table:** `mfa_values (user_id, method ∈ {totp, backup_codes}, value text)`. There are no schema changes.
- **Legacy BookStack rows** are Laravel `encrypt()` envelopes: AES-256-CBC with `APP_KEY`, encoded as `base64(json{iv, value, mac, tag})`, where `mac = HMAC-SHA256(iv_b64 ‖ value_b64)`.
  - The plaintext is a PHP-serialized **string**. TOTP stores `s:<n>:"<BASE32>";`. Backup codes store `s:<n>:"<json_encode(codes)>";`.
  - OxShelf reads them with a constant-time MAC check before decryption, PKCS#7 unpadding, and a bounded parser that accepts **only** `s:<byte length>:"<bytes>";` with nothing trailing. It never runs PHP `unserialize`.
  - After that, the value is validated per method: a Base32 secret of 16 to 128 characters, or at most 16 codes matching `[a-z0-9]{5}-[a-z0-9]{5}`.
- **OxShelf rows:** `oxshelf-mfa:v1:<base64url(nonce ‖ ciphertext ‖ tag)>`, using AES-256-GCM with a key derived by HKDF-SHA256 from `APP_KEY` (info `oxshelf mfa_values v1`) and associated data `"<user_id>:<method>"`.
  - The plaintext is JSON: `{"v":1,"secret":…,"last_step":…}` for TOTP and `{"v":1,"codes":[…]}` for backup codes.
  - A legacy row is rewritten on its first successful verification or update. The migration is **one-way**: BookStack can't read rewritten rows, so a rollback means re-enrollment or an admin reset.
- **`BackupCodeService`:**
  - It generates 16 CSPRNG codes of the form `xxxxx-xxxxx` (`[a-z0-9]`), unique after lowercasing.
  - Input is cleaned as `lowercase(replace(' ', '-', php_trim(code)))`.
  - Matching is constant time across the whole set.
  - A used code removes every matching copy (closing legacy duplicates) by transactional compare-and-swap and deduplicates v1 writes.
  - Fewer than 5 remaining codes shows a warning.
- **`MfaVerificationLimiter`:** keys `mfa-attempt::user::<id>` and `mfa-attempt::request::<ip>`, decaying after 60 s. Each attempt increments both keys before the check. The 6th attempt per user or the 61st per IP within a minute clears the partial login and returns `429` with a redirect to `/login`. Success decrements both keys.

### MFA routes and flows (`M5a`)

| Route | Middleware | Behaviour |
| --- | --- | --- |
| `GET /mfa/setup` | `mfa-setup` | Lists the user's methods |
| `GET /mfa/totp/generate` | `mfa-setup` | Keeps the session secret `mfa-setup-totp-secret` (32 Base32 characters for new enrollments) and renders the `otpauth://` URL and a QR SVG from `laravel-rust-qrcode` (192 px, margin 4, `rgb(32,110,167)` on white) |
| `POST /mfa/totp/confirm` | `mfa-setup` | Requires a `code` of 4 to 12 characters that verifies, upserts the row, and records `mfa_setup_method` (`totp`) |
| `GET /mfa/backup_codes/generate` | `mfa-setup` | Generates a new set each visit and offers it as a `data:application/octet-stream;base64,…` download |
| `POST /mfa/backup_codes/confirm` | `mfa-setup` | Saves the set and records `mfa_setup_method` (`backup-codes`). Without a set in the session, returns `500` with `No generated codes found in the session` |
| `GET /mfa/verify` | `guest` | Uses `?method` when the user has it; otherwise `totp` before `backup_codes` |
| `POST /mfa/totp/verify` | `guest` | Rate-limited. SHA-1, 6 digits, 30 s, window ±1. Verifies directly against the `FOR UPDATE`-locked enrollment and accepts only a time step greater than the stored `last_step`, with a compare-and-swap |
| `POST /mfa/backup_codes/verify` | `guest` | Rate-limited. Requires a `code` of 8 to 12 characters and spends it once |
| `DELETE /mfa/{method}/remove` | `auth` | Ignores unknown methods and records `mfa_remove_method` |
| `DELETE /settings/users/{id}/mfa` | `auth` + `users-manage` | Non-admins can't reset administrators. Records `user_mfa_reset` and invalidates the target's other sessions |

- `mfa-setup` admits a signed-in user, or a pending-login user whose MFA is required and who has no enrolled methods.
- Completing enrollment from a pending login redirects to `/login` with `auth.mfa_setup_login_notification`. Completing it while signed in redirects to `/mfa/setup`.
- A successful verification marks the session verified, finishes the original login (with its original `method`), and redirects to the same-origin intended URL.
- A role with `mfa_enforced = 1` makes MFA required for all its members.
- The views are BookStack's `resources/views/mfa/*` and `mfa/parts/*`, migrated through `oxblade`.

### External account linking and `GroupSyncService` (`M5-base`)

- **OIDC, SAML2 and LDAP** match **only** on exact-byte `users.external_auth_id` (`utf8mb4_bin` + `OCTET_LENGTH` + byte comparison), rejecting blank IDs and failing closed on legacy duplicates, serialized under `lock_domain` + `FOR UPDATE`. There is no email-based linking.
  - If no user has the external ID and the email belongs to another account, the login fails with `errors.error_user_exists_different_creds`.
  - A new account gets a random 32-character password, `email_confirmed = 0`, the default registration role, the `registration-restrict` domain check and an `auth_register` activity.
  - An existing account's name and email aren't updated on later logins.
- **Socialite** links on `social_accounts (driver, driver_id)`. `driver` is lowercased and `avatar` is always stored as `''`.
  - A signed-in user who completes a callback attaches the account. If the account belongs to the user or to someone else, they get the `social_account_existing` or `social_account_already_used_existing` error.
  - A guest with a linked account is signed in.
  - A guest without one is registered when `<P>_AUTO_REGISTER` is on, even if `registration-enabled` is off. Otherwise they get `social_account_not_used`, with registration instructions only when `registration-enabled` is on and `AUTH_METHOD` is neither `ldap` nor `saml2`.
  - Registration rejects any existing email.
  - `<P>_AUTO_CONFIRM_EMAIL` confirms only provider-verified emails. With `registration-restrict` set, auto-registration also needs a verified email.
- **`GroupSyncService::sync(user, groups, remove_from_groups)`:**
  - Each IdP group becomes `replace(' ', '-', php_trim(ascii_lower(group)))`.
  - A role whose `external_auth_id` is non-empty matches when any entry of `ascii_lower(external_auth_id)` equals a normalized group. Entries are split on commas **not** preceded by a backslash (`(?<!\\),`); each is `php_trim`med, then `\,` is unescaped to a literal `,`. Entries are **not** space-to-hyphen normalized. So `Wiki\,Admins` matches the group `wiki,admins`, `Editors, Writers` matches either `editors` or `writers`, and `Wiki Admins` or `Wiki\, Admins` never match, because the normalized group would contain `-` where the entry keeps a space.
  - A role with an empty `external_auth_id` matches when `replace(' ', '-', php_trim(ascii_lower(display_name)))` equals a normalized group.
  - Comparison is strict byte equality. `ascii_lower` is ASCII-only (PHP ≥ 8.2 `strtolower`), and `php_trim` strips `" \t\n\r\0\x0B"`.
  - Every role takes part, including `admin` and `public`.
  - With `remove_from_groups`, the user's roles are replaced by the matched set and then the default registration role is attached. Otherwise matched roles are added.
  - Sync runs in one transaction, before `LoginService::login`, and rebuilds user-role authorization.

### OIDC and Socialite (`M5b`)

- **OIDC routes:** `POST /oidc/login`, `GET /oidc/callback` and `POST /oidc/logout` (`guard:oidc`).
- **Login:** scopes are `openid profile email` plus `OIDC_ADDITIONAL_SCOPES`. Login uses PKCE S256 (`oidc_pkce_code`), state `oidc_state = "<time>:<state>"` (single use, valid for 180 s) and a nonce bound to the session.
- **Token exchange:** HTTP Basic client authentication.
- **ID token:**
  - `alg` must be in `OIDC_ALLOWED_ALGS` and match the key type.
  - Keys come from `OIDC_PUBLIC_KEY` or from discovered JWKS filtered to `kty=RSA` and `use=sig`.
  - `iss` must match exactly.
  - `aud` must contain the client ID and have exactly one value.
  - `azp`, if present, must equal the client ID.
  - `exp + 120 > now`, and `iat` must be within `[now - 86400, now + 120]`.
  - `sub` must be non-empty.
  - The nonce must match.
- **Discovery:**
  - Discovery fetches `<issuer>/.well-known/openid-configuration`, requires an exact `issuer` match, and caches the result for 15 minutes.
  - Endpoints and `jwks_uri` must be `https://`.
  - Server-side fetches follow no redirects, time out after 5 s, and stop at 64 KiB (256 KiB for JWKS).
- **Userinfo** is fetched only when the ID token lacks a value. Its `sub` must equal the ID token's `sub`.
- **Avatars:** `OIDC_FETCH_AVATAR` fetches the `picture` claim through `SsrUrlValidator`.
- **Dumps:** `OIDC_DUMP_USER_DETAILS` returns the validated claims only.
- **Logout:** `POST /oidc/logout` redirects to the end-session endpoint with `id_token_hint` and `post_logout_redirect_uri`, when one is enabled.
- **Socialite routes:**
  - `GET /login/service/{driver}` starts a login, or a link when the user is signed in.
  - `GET /login/service/{driver}/callback` handles the response.
  - `POST /login/service/{driver}/detach` (`auth`) removes the link and redirects to `/my-account/auth#social-accounts`.
  - `GET /register/service/{driver}` (`guest`) requires `AUTH_METHOD=standard` and `registration-enabled`.
- **Socialite drivers:** `google` (with `select_account` when `GOOGLE_SELECT_ACCOUNT` is set), `github`, `facebook`, `slack`, `twitter` (OAuth 1.0a), `azure`, `okta`, `gitlab`, `twitch`, `discord`.
  - The redirect URI is `<APP_URL>/login/service/<driver>/callback`.
  - An unknown driver returns `404`. An inactive driver shows `errors.social_driver_not_configured`.
  - OAuth2 drivers check single-use session `state`, and use PKCE S256 where the provider supports it.

### GitHub organization sign-in and GitHub-only mode (beyond BookStack; ADR 0018)

BookStack has no such feature. Without the new keys, GitHub sign-in behaves exactly as above.

- **Configuration:**
  - `GITHUB_ALLOWED_ORGS`: up to 10 comma-separated `<name>:<id>` pairs. The name is a GitHub login and is
    ASCII-lowercased; the ID is the organization's numeric ID.
  - `GITHUB_LOGIN_ONLY` (default `false`).
  - `GITHUB_ORG_RECHECK_MINUTES` (default `480`, range 5 to 10080).
  - `AUTH_AUTO_INITIATE` also applies in GitHub-only mode.
  - These stop startup: an invalid value; a set but empty list; a list without an active GitHub driver;
    GitHub-only mode with `AUTH_METHOD` other than `standard`, without an active GitHub driver, with another
    social driver active, or without `APP_KEY`.
- **Scope:** with the list set, the GitHub driver requests `user:email` and `read:org`.
- **Membership check:**
  - It runs on every GitHub callback (sign-in, linking and registration), after the state, driver and PKCE
    checks and before any account is touched.
  - For each listed organization in order, OxShelf sends
    `GET https://api.github.com/user/memberships/orgs/{name}`. It stops at the first accepted membership.
    One 10 s deadline covers all of these requests.
  - It accepts only `200` with a typed body: `state == "active"`, `role` in `admin` or `member`,
    `organization.id` and lowercased `organization.login` equal to the configured pair, and `user.id` equal
    to the raw `/user` `id`, both compared as `u64`.
  - Refusal reasons: `pending` (a valid pending invitation), `not_member` (every organization answered
    `404`), or `unverified` (anything else).
  - A refusal flashes the message for its reason, records an audit-only `auth_login_refused` activity (no
    webhooks) and a `warn` log line, and redirects to `/login`, or to "My account" for a signed-in member
    linking GitHub.
- **Registration:**
  - With the list set, the email is the single `primary`, `verified` entry from OxShelf's own
    `GET https://api.github.com/user/emails?per_page=100`, under a 10 s deadline.
  - It's refused when there is no such entry, more than one primary, 100 or more entries (a full page), a failed request,
    or a driver email that differs.
  - That address counts as verified for `registration-restrict` and `GITHUB_AUTO_CONFIRM_EMAIL`.
  - Matching stays by GitHub user ID; there is no email linking.
- **GitHub-only mode:**
  - The login page gets `github_only` and shows only GitHub. With auto-initiation, `GET /login` redirects to
    `/login/service/github`, except when an error is flashed or with `?prevent_auto_init=true`.
  - These routes answer `404` straight after path normalization, before body parsing, CSRF, throttling and
    mail, for every method: `POST /login`, `/register`, `/register/service/*`, `/password/email`,
    `/password/reset` and `/password/reset/*`, and `/register/invite/*`. A pending `register` callback action
    is refused too.
  - Admin invitations (web and `send_invite` in the API) are refused, and so is detaching GitHub. Email
    confirmation routes stay open.
- **Session evidence:**
  - A session carries `AuthEvidence { user_id, kind: GithubOrg | SignInCode, at }`. It's carried through
    pending MFA and confirmation, and across same-user rotations.
  - One shared check covers web, cookie API, metadata and pending-MFA requests. With the list set, it ends
    `GithubOrg` sessions at `at + GITHUB_ORG_RECHECK_MINUTES`. With the list and GitHub-only mode both set,
    it also ends sessions without evidence, and code sessions on the same clock.
- **Token:** the GitHub access token is used only for the membership and email lookups. It is never
  logged, stored, flashed or rendered.
- **`oxshelf:sign-in-code --id=<id>|--email=<email>`:**
  - It prints a one-time code that is valid for 15 minutes, and the page `<APP_URL>/login/code`. The code
    is HMAC-SHA256 under an HKDF subkey of `APP_KEY`, over the user ID, expiry, security epoch and a nonce.
    It never appears in a URL.
  - `POST /login/code` (CSRF, throttle scope `sign-in-code`) verifies the code. Under the account lock, it
    checks the expiry again, compares the epoch and bumps it, then signs in through `LoginService` with the
    method `sign_in_code`. MFA applies.
  - Every password write (reset, accepted invitation, admin replacement, `create-admin --initial`, self-service change) advances
    the security epoch in its transaction, so it revokes outstanding codes. A self-service change rebinds
    the current session to the new epoch.
  - It exists only in GitHub-only mode: otherwise the route answers `404` and the command refuses. It skips the
    organization check.
  - Startup in GitHub-only mode refuses BookStack's seeded administrator account while it still accepts
    BookStack's default password.

### LDAP and SAML2 (`M5c`)

- **LDAP:**
  - A system bind, anonymous when `LDAP_DN` or `LDAP_PASS` is unset.
  - A subtree search with `LDAP_USER_FILTER`, where `{user}` and `${user}` become the username with **every byte** hex-escaped (PHP `ldap_escape($v, '', 0)`).
  - A user bind with the server-returned DN. Empty or whitespace passwords are rejected before binding.
  - `external_auth_id` is the ID attribute (`BIN;` gives hex), falling back to the DN.
  - The email comes from the LDAP attribute, or from the login form after a `request-email` prompt.
  - Groups come from `LDAP_GROUP_ATTRIBUTE` DNs, resolved recursively (at most 32 levels and 1024 groups) and reduced to their first RDN value as `ldap_explode_dn($dn, 1)[0]` gives it.
  - Encrypted LDAP transport is mandatory: `ldap://` defaults to `LDAP_START_TLS=true` and fails closed; plaintext `ldap://` with `LDAP_START_TLS=false` is rejected. `ldaps://` uses implicit TLS. `LDAP_TLS_CA_CERT` accepts a file or a directory.
  - `LDAP_THUMBNAIL_ATTRIBUTE` is capped at 1 MiB and decoded as an image.
- **SAML2 routes:**
  - `POST /saml2/login` sends an HTTP-Redirect AuthnRequest and flashes `saml2_request_id`.
  - `POST /saml2/logout` sends an SLO request with the email NameID and `saml2_session_index`.
  - `GET /saml2/metadata` returns `text/xml`, with SP entity ID `<APP_URL>/saml2/metadata`.
  - `GET /saml2/sls` validates the signature over the raw query string.
  - `POST /saml2/acs` runs without session or CSRF middleware. It stores the AEAD-encrypted `SAMLResponse` in the cache under `saml2_acs:<16 chars>` for 10 s (bounded to 1024 entries / 16 MiB total, with periodic and opportunistic expiry cleanup) and redirects to `GET /saml2/acs?id=…`.
  - `GET /saml2/acs` takes the cache entry (single use) and processes the response.
- **Validation:**
  - DTDs and external entities are off.
  - The response must hold exactly one assertion, and the signature must cover the consumed response or assertion (protection against XSW variants 1–8).
  - Exclusive C14N is required. Signatures are checked only against configured or metadata certificates. SHA-1 is rejected unless overridden.
  - `Destination`, `Recipient`, `Audience`, `Issuer`, `NotBefore`, `NotOnOrAfter` and `InResponseTo` (when a request is pending) are checked.
  - Assertion IDs can't be replayed.
- **User details:**
  - The external ID is `SAML2_EXTERNAL_ID_ATTRIBUTE` or the NameID.
  - The email is `SAML2_EMAIL_ATTRIBUTE`, falling back to the NameID when it is a valid email.
  - The display name joins the `SAML2_DISPLAY_NAME_ATTRIBUTES` values and falls back to the external ID.
  - Groups come from an array-valued `SAML2_GROUP_ATTRIBUTE`.
- **Dumps:** `SAML2_DUMP_USER_DETAILS` returns `{id_from_idp, attrs_from_idp, attrs_after_parsing}`, and only after validation.
- **Metadata autoload:** `SAML2_AUTOLOAD_METADATA` requires `https://` on `SAML2_IDP_ENTITYID` and every redirect hop through `SsrUrlValidator::get_bytes_https_only`.
- **Views:** `auth/login`, `auth/login-initiate` and `auth/parts/login-form-{standard,ldap,oidc,saml2}` render the active method and the social buttons.

### Companion crates

| Crate | Stage | Contract OxShelf relies on |
| --- | --- | --- |
| `laravel-rust-google2fa = "0.1"` | `M5a` | RFC 6238 TOTP. Generates Base32 secrets of a configurable length. Builds `otpauth://` URLs identical to `pragmarx/google2fa v9.1.0` `getQRCodeUrl`. Verifies with a window and returns the matched time step, for replay tracking. Compares in constant time |
| `laravel-rust-qrcode = "0.1"` | `M5a` | SVG rendering with size, margin and two-colour fill |
| `laravel-rust-oidc = "0.1"` | `M5b` | Discovery with exact issuer match, JWKS parsing and filtering, JWS verification with an explicit allowlist and key-type binding, PKCE S256, nonce, a token client with Basic auth and no-redirect fetches with size caps, signed or JSON userinfo |
| `laravel-rust-socialite-providers = "0.1"` | `M5b` | The 10 BookStack drivers, including Twitter OAuth 1.0a, Azure tenant, Okta base URL and self-hosted GitLab. Provides state, PKCE where supported, normalized `id`, `email`, `name` and `avatar`, and an explicit email-verified signal where the provider has one |
| `laravel-rust-ldap = "0.1"` | `M5c` | LDAPv3 bind (simple and anonymous), search and read, StartTLS and LDAPS over `rustls` with a custom CA and an insecure opt-in, referral control, RFC 4515 and full-byte escaping, `ldap_explode_dn`-compatible RDN parsing, and a mock server for tests |
| `laravel-rust-saml2 = "0.1"` | `M5c` | An XML parser with DTDs and external entities off and resource limits. XML-DSig with exclusive C14N, enveloped signatures and the reference-to-consumed-element rule. Optional assertion decryption. Redirect and POST bindings, SP metadata, an SLO request and response, raw-query signature checks, and php-saml-compatible error reasons |

## M6: MCP server (OAuth 2.1, permissions, and client attribution)

ADR 0010 and threat-model items T25–T31 govern M6.

### Stages

| Stage | Prerequisite | Scope |
| --- | --- | --- |
| `M6-base` | M5 merged (`2511a0a0`) and published `laravel-rust-mcp-oauth 0.1` | ADR 0010, SPEC M6, threat model T25–T31, `McpConfig` (`MCP_ENABLED`, `MCP_OAUTH_*`, `MCP_ALLOWED_ORIGINS`), additive `{prefix}oxshelf_migrations` ledger, `Permission::AccessMcp` (`access-mcp`) seeded once from `access-api` during one-way upgrade, five `laravel-rust-mcp-oauth`-compatible MySQL/MariaDB OAuth 2.1 tables and transactional `McpOAuthStore`, `{prefix}mcp_revision_attributions` and `{prefix}mcp_activity_attributions` tables with `with_mcp_attribution` task-local hooking into revisions/activities, optimistic `expected_revision_count` conflict checks (`DomainError::Conflict`), role form checkbox and translation |
| `M6a` | `M6-base` | Mount-aware RFC 9728 (`/.well-known/oauth-protected-resource<mount>/mcp`) and RFC 8414 (`/.well-known/oauth-authorization-server<mount>`) discovery, OAuth 2.1 endpoints (`<mount>/oauth/{register,authorize,approve/{id},token,revoke}`) reusing `laravel-rust-mcp-oauth::protocol` + DNS-pinned `fetch::HttpDocuments`, OxBlade approval UI with `AppVerdict` look-alike warnings and framing/no-store headers, `<mount>/my-account/auth` connected-apps revocation UI, admin MFA reset MCP grant revocation, `POST <mount>/mcp` Streamable HTTP JSON-RPC 2.0 server with full BookStack tool suite (`search_wiki`, shelf/book/chapter/page/comment/tag/revision tools), web revisions attribution display, and end-to-end `rmcp 3.12` + live MariaDB 10.6 integration suite |

### Scopes and permissions

- `access-mcp` is a dedicated role permission seeded once from `access-api` on fresh installs and one-way BookStack upgrades (recorded in `{prefix}oxshelf_migrations` so later revocations stick).
- Supported OAuth scopes:
  - `mcp:read` (default, advertised with `offline_access` on 401 challenges) — search and read visible shelves, books, chapters, pages, tags, comments, and (with `RevisionViewAll`) page revisions.
  - `mcp:write` (explicit opt-in) — create and edit shelves, books, chapters, pages (requiring `expected_revision_count`), tags, comments, and revision restore.
  - `mcp:delete` (explicit opt-in) — soft-delete shelves, books, chapters, pages (to recycle bin), and delete comments.
- Every MCP tool enforces both the required OAuth scope (missing scope returns HTTP `403` with `WWW-Authenticate: Bearer error="insufficient_scope", scope="...", resource_metadata="..."`) and BookStack's exact `JointPermission` / `PermissionApplicator` rules (`RevisionViewAll` checked separately from page view).

### Optimistic concurrency and client attribution

- `update_page` and `restore_page_revision` require `expected_revision_count` and reject stale writes inside the domain lock with `DomainError::Conflict` (returning `current_revision_count` and `updated_at`), preventing silent overwrites.
- Every MCP mutation records the authenticated user as author alongside server-derived OAuth client/agent attribution in `{prefix}mcp_revision_attributions` and `{prefix}mcp_activity_attributions`, distinguishing `Verified`, `LocalProgram`, `Unreviewed`, and `Lookalike` clients so unverified clients cannot spoof verified brand names.

### Companion crate

| Crate | Stage | Contract OxShelf relies on |
| --- | --- | --- |
| `laravel-rust-mcp-oauth = "0.1"` | `M6-base`, `M6a` | Pure-Rust OAuth 2.1 / MCP protocol rules (RFC 9728 / RFC 8414 metadata, PKCE S256, CIMD & DCR validation, redirect URI exact matching, known-client & Unicode confusable look-alike classification, scope parsing/narrowing, `WWW-Authenticate` challenges, 256-bit prefixed token generation and SHA-256 digests) and DNS-pinned HTTPS-only port-443 CIMD `Documents` fetcher (`HttpDocuments` / `FakeDocuments`) |

## M7: Maintenance CLI, utility routes, upgrade rehearsal, fuzzing, and security audit

ADR 0011 and threat-model items T32–T35 govern M7.

### Utility and metadata routes (`M7a`)

- **`GET /status`:** Checks live database (`migrations` count > 0), bounded cache put/pull roundtrip with a random key under `status_probe`, and ephemeral session store write/read/cleanup without issuing a visitor `Set-Cookie` header. Returns `{"database": bool, "cache": bool, "session": bool}` with HTTP `200` when all three succeed and `500` otherwise, `Cache-Control: no-store`.
- **`GET /robots.txt`:** `text/plain; charset=utf-8`. Honors `ALLOW_ROBOTS` (`true` → `Disallow:`, `false` → `Disallow: /`); when unset, falls back to `app-public`.
- **`GET /manifest.json`:** Matches `PwaManifestBuilder` (`name`, `short_name`, `start_url`, `scope`, `display`, `background_color`, `description`, `theme_color`, `launch_handler`, `orientation`, and all 6 icons respecting `app-icon*` settings and `<mount>`) without mutating sessions. Anonymous dark mode uses `APP_DEFAULT_DARK_MODE` (default `false`).
- **`GET /opensearch.xml`:** `application/opensearchdescription+xml; charset=utf-8` with XML-escaped `ShortName` truncated to 16 display columns, matching BookStack’s `mb_strimwidth`, localized `common.opensearch_description`, 5 PNG icon sizes, `<APP_URL>/search?term={searchTerms}`, and self URL `<APP_URL>/opensearch.xml`.
- **`GET /licenses`:** CSP-nonce-safe HTML page displaying OxShelf MIT license, BookStack MIT license and trademark notice, Rust crate license summary, and BookStack JS/editor/icon licenses (`lexical`, `tinymce`, `bookstack-dist-js`, `material-icons`) via confined `O_NOFOLLOW` reads.

### Maintenance CLI (`M7a`)

- **All 16 `bookstack:*` commands** honoring `DB_TABLE_PREFIX`, parameterized SQL, and non-interactive `-n`/`--no-interaction` & `-f`/`--force` flags:
  - `bookstack:assign-sort-rule`, `bookstack:cleanup-images`, `bookstack:clear-activity` (`DELETE` instead of `TRUNCATE` to respect `mcp_activity_attributions` FK cascade), `bookstack:clear-revisions`, `bookstack:clear-views`, `bookstack:copy-shelf-permissions`, `bookstack:create-admin` (supporting `--initial` for BookStack and OxShelf seed accounts, using the shared password validator, hiding interactive passwords on Unix terminals, and assigning an undisclosed random password to external-ID-only accounts), `bookstack:delete-users`, `bookstack:install-module` (hardened ZIP + DNS-pinned HTTPS fetch + PHP-only warning), `bookstack:refresh-avatar` (DNS-pinned `AVATAR_URL` fetch + `laravel-rust-image` validation), `bookstack:regenerate-permissions`, `bookstack:regenerate-references`, `bookstack:regenerate-search`, `bookstack:reset-mfa` (domain-locked epoch bump before MFA and session deletion and MCP grant revocation), `bookstack:update-url` (parameterized `REPLACE` for plain fields and decoded string replacement in JSON settings), and `bookstack:db-utf8mb4` (preserving `users.external_auth_id` `utf8mb4_bin` and skipping binary-collated `mcp_*` tables).
- **`oxshelf:migrate-from-bookstack`:** MySQL/MariaDB only in v1 (rejecting Postgres/SQLite with v2 note). Default `--dry-run` checks for MySQL 8.0+ or MariaDB 10.6+ and the required MCP binary collation, then audits baseline schema/ledger, `users.external_auth_id` collation, `mfa_values` legacy vs OxShelf `v1` vs unreadable row counts (verifying `APP_KEY` without exposing secrets), `access-mcp` seeding preview, `local_secure_restricted` storage readiness, and `APP_THEME` preflight (`--json` supported). `--apply` requires a compatible baseline and executes idempotent one-way `schema::migrate_oxshelf` (and optional `--rebuild-indexes`).
- **`oxshelf:sign-in-code`** (beyond BookStack, ADR 0018): a one-time sign-in code for an operator, valid for 15 minutes; see the M5b section on GitHub organization sign-in.
- Existing entrypoints (`serve`, `migrate`, `reindex-search`, `theme-migrate --preflight [path] [--json]`) remain supported.

### Upgrade rehearsal, fuzzing, and security audit (`M7b`)

- **Sequential PHP BookStack → OxShelf upgrade rehearsal:** End-to-end rehearsal using real PHP `oxshelf-bookstack-oracle:v26.09.3` (`conformance/bookstack/rehearse-upgrade.sh`) plus deterministic CI suite (`crates/oxshelf/tests/m7_upgrade_rehearsal_mysql.rs`) verifying `DB_TABLE_PREFIX`, overlapping IDs across entity types, non-UTC `APP_TIMEZONE`, `local_secure_restricted` images, legacy Laravel `mfa_values` verification + one-way `v1` rewrite, `$2y$` passwords, `access-mcp` one-time seeding, permissions, search, REST API, and MCP OAuth.
- **Fuzz targets & committed corpora:** Standalone `fuzz/` workspace with 20 libFuzzer targets (`mfa_legacy_envelope`, `search_options`, `page_includes`, `cross_links`, `zip_import_reader`, `http_range_mime`, `listing_query`, `ssr_url_validator`, `group_sync_matching`, `url_mount_confinement`, `svg_sanitizer`, `doc_roundtrip`, `doc_validate_render`, `wikilinks`, `github_membership`, `github_emails`, `sign_in_code`, `mirror_front_matter`, `mirror_document`, `wiki_purifier_batches`), committed seed corpora under `fuzz/corpus/`, and CI replay tests in `crates/oxshelf-core/tests/fuzz_corpora.rs`.
- **Independent security audit:** Read-only Codex `gpt-6.2-astra` (`xhigh`) audit across M0–M7 against `design/threat-model.md` (T1–T35).

## M8: Packaging, OpenTelemetry, docs, and v1 release (ADR 0012)

- **Self-contained single binary:** `crates/oxshelf` stores `lang/`, `resources/`, and `public/` inside the crate package and compiles a deterministic gzipped binary bundle via `build.rs` embedded into the executable. `oxshelf::RuntimeAssets` serves built-in templates, icons, locales, JS/CSS bundles, and license texts directly from `data_dir` when present or from a validated process-private `0700` staging directory otherwise, keeping operator state (`.env`, `storage/`, `public/uploads/`, `themes/`) cleanly in `data_dir` (`OXSHELF_DATA_DIR` or `.`).
- **CLI operational flags & OCI container:** `--version` / `-V` exits immediately without I/O; `--healthcheck` performs a bounded loopback `GET <mount>/status` check; `serve` installs graceful `SIGINT`/`SIGTERM` shutdown. Root `Dockerfile` uses digest-pinned `ubuntu:24.04`, non-root `USER 65532:65532`, `/data` volume, and `HEALTHCHECK CMD ["/opt/app/oxshelf", "--healthcheck"]`.
- **Built-in OpenTelemetry configuration:** `OtelConfig` validates standard `OTEL_*` variables (`OTEL_EXPORTER_OTLP_*`, `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_TRACES_SAMPLER*`, `OTEL_SDK_DISABLED`, `OTEL_TRACES_EXPORTER`), redacts collector headers in `Debug`, stays disabled by default, wires `laravel-rust`'s `opentelemetry` feature (`init_logging()` + `LogGuard` flush on shutdown), and instruments `web_router` HTTP requests with W3C `traceparent`/`tracestate` context while excluding `/status` and omitting query strings, cookies, and authorization headers.
- **Release channels & docs:** `kit-v0.3.10` `app-port` workflow publishes all 6 workspace crates to crates.io, attested Linux `x86_64` and `aarch64` tarballs, and an attested multi-platform GHCR OCI image, alongside the full `docs/` suite and `docs/home.toml` for `oss.bowerbird.si`.

## v2 Architecture (Waves 0–6; ADRs 0013–0015)

OxShelf v2 keeps the Laravel-for-Rust server monolith and replaces BookStack's legacy v1 UI and MySQL-only storage with:

- **UI stack (ADR 0013):** `oxblade 0.6+` + `oxblade-basecoat 0.3+` (Basecoat v1.3.0 / Tailwind CSS v4 + OxShelf flat high-density theme + self-hosted Geist / Geist Mono fonts) + `oxwire 0.3+` (Livewire 4 CSP build under strict `'nonce-...' 'strict-dynamic'` on a unified `/wire/update` host with per-component guards) + small vanilla JS controllers. No Leptos/WASM islands and no built-in "Ask the Wiki" LLM chat (users connect their own AI client over OxShelf's OAuth 2.1 MCP server).
- **Multi-database storage & cutover (ADR 0014):** PostgreSQL, SQLite (WAL + busy timeout), and MySQL 8.0 / MariaDB 10.6 behind a single dialect-aware database layer preserving exact-byte collations (`utf8mb4_0900_bin` / `utf8mb4_nopad_bin` / `COLLATE "C"` / `BINARY`) plus an offline-guarded, checksum-verified `oxshelf migrate-db` cutover tool.
- **Knowledge graph & unified document contract (ADR 0015):** Additive v2 tables (`oxshelf_page_extensions`, `oxshelf_page_ancestors`, `oxshelf_revision_docs`, `oxshelf_wikilinks`) preserving BookStack's physical `entities` / `entity_page_data` / `page_revisions` schema; optional nested sub-pages (depth cap 16), `[[wikilinks]]` and permission-checked backlinks, optional workflow status + frontmatter, and an internal `oxshelf_core::doc` ProseMirror JSON validator/renderer paired with a prebuilt MIT Tiptap block editor (`wire:ignore`, draft-isolated autosave, atomic locked publish).
- **Optional hybrid search & platform (Waves 4–5):** Strictly opt-in hybrid lexical + vector RRF search (`EMBEDDINGS_PROVIDER=none` default, pre-filtered through `PermissionApplicator` before scoring) and near-duplicate reporting; generated OpenAPI 3.1 (`/api/openapi.json`) + self-hosted strict-CSP Scalar (`/api/reference`) alongside preserved BookStack `/api/docs*`; HMAC-signed webhooks with delivery logs; and permission-rechecked watch digests.

### Wave 3 editor and asset migration

The browser uses the same Tiptap Blocks or CodeMirror Markdown editor on the
inline reader, the page edit route, and the draft edit route. The
`wysiwyg` and `wysiwyg2024` identifiers select Blocks. Creating a page starts
with a read-only GET followed by a CSRF-protected draft POST from the browser.
Publishing and autosave enforce both the published revision and the private
draft generation. Discarding an unpublished draft also checks its generation.

Discussion mutations use the permission-checked comment repository. The
media manager uses session-bound OxWire uploads on a private disk, including
signed raster previews with a sandbox CSP. Gallery and attachment operations
check the page, chapter, book, and parent-page chain. Legacy HTTP writes and
import projections retain their existing contract.

Interactive pages use `dist/v2.css` and `dist/shell.js`. The BookStack
export stylesheet remains on export layouts. The legacy BookStack browser
editor bundles and TinyMCE files described under M2 are no longer distributed.
The `/licenses` page lists the editor bundle, Lucide, Livewire CSS, and Material
Icons alongside the OxShelf and BookStack notices.

## Markdown folder mirror (ADR 0017)

`oxshelf mirror:markdown <folder> --book=<slug>` mirrors a local folder of Markdown files into one existing,
empty book, one way. It is the first slice of Two-Way Git Sync (`GIN-5058`): no Git operation, credential,
webhook or network request is involved, and keeping the folder current is the operator's job (for example
a Git checkout updated on a timer, then the mirror).

- **Source of truth:** the files. A run brings the book in line with the folder: added, changed, renamed,
  moved and deleted files are handled. A run over unchanged files writes nothing and creates no revision.
- **Identity:** a front matter key (`id` by default, `--id-key`) when present, otherwise the relative path;
  a rename without an id is recognised by identical file bytes.
- **Hierarchy:** the folder is the book; first-level subfolders are chapters; deeper subfolders are folder
  pages (their `README.md`, or a generated index) with their files as sub-pages; a `README.md` in the book
  or a chapter is its first page.
- **Content:** YAML front matter is removed from the body; `title`, `tags` and `status` map to the page
  name, tags and workflow status; the rest is stored in the page's front matter column. Bodies render with
  the Markdown editor's dialect, get GitHub-style heading IDs, and always pass the wiki HTML purifier.
  Fenced `mermaid` blocks are drawn by the reader.
- **Links:** relative links between mirrored files, fragments included, become permalinks to the mirrored
  pages. Fragments resolve against the IDs the sanitized page keeps; any other fragment is reported. Links to other files or outside the folder use `--files-url` / `--images-url` when given;
  otherwise they lose their target and are reported. Nothing points at a wrong page.
- **Read-only:** each write operation refuses mirrored pages and chapters, and new content in a mirrored
  book, after its ordinary authorization, through the web UI, REST API (409) and MCP server, with a message
  naming the source file. Comments, permissions and deleting the whole book stay available. Entity
  permissions on mirrored chapters and pages survive updates, moves and renames; a run that would remove
  restricted content stops unless `--allow-restricted-removal` is given. The page shows
  the file it comes from. `oxshelf mirror:detach --book=<slug>` makes the content ordinary and editable
  again.
- **Safety:** the walk opens every folder and file relative to its parent's handle without following
  symbolic links, enforces entry, size and depth limits, and runs no command. Front matter and link
  handling have fuzz targets (T40). Pages over the purifier's per-call limits are sanitized in whole
  top-level blocks, and a single oversized table or list in batches of its rows or items, on every read and
  write path: byte-identical to one purifier pass when the HTML parses without repairs, otherwise purifier
  pieces joined inside purifier start tags, sanitized again until stable, and accepted only when the joined
  bytes parse to the tree the pieces describe. Every batched page is stored only when reading it back
  returns the same bytes; pages within the limits take the 0.3.1 path (ADR 0017, section 6).
- **Report:** `--dry-run` prints the plan and writes nothing; every run reports created, updated, moved,
  removed and unchanged entries and the unresolved links (up to 10,000 of each kind, then a count); exit
  codes are 0 done, 1 failed with nothing saved, 2 usage error, 3 finished (anything changed is saved) but
  the report could not be written (`--json` for machines).
  A run plans without the domain lock and applies in one domain transaction, so an unchanged folder never
  blocks writers once the book is claimed (the first run claims it, even for an empty folder) and a failure
  leaves nothing half-done.
- **Storage:** additive `oxshelf_mirrors` and `oxshelf_mirror_entries` tables in the `oxshelf_migrations`
  ledger on SQLite, PostgreSQL, MySQL and MariaDB.

## Deferred post-v2 work

Two-Way Git Sync (`GIN-5058`) and 3rd-party wiki importers are deferred post-v2. Its first slice, the one-way
Markdown folder mirror, is specified above (ADR 0017); two-way sync, Git operations inside OxShelf, credentials and
push webhooks remain deferred. CRDT multiplayer (`GIN-4916`) is canceled.
