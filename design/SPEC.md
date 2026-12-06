# OxShelf specification (M0–M1)

OxShelf is a self-hosted knowledge base on Laravel for Rust, porting [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf). M0 boots a new MySQL or MariaDB schema or recognizes a migrated BookStack database. M1 implements the unified wiki entity domain, BookStack's `joint_permissions` authorization model, drafts and revisions, `$2y$` authentication, roles, users, settings, recycle bin, `oxblade`-migrated core views with `oxblade-icons`, BookStack's stock vanilla TypeScript/JS and Sass assets, and the full core CRUD web flow.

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

## Deferred work

M2 adds full WYSIWYG/Markdown/TinyMCE/draw.io editors, image storage modes, attachments, comments, tags, templates, sort rules, and search indexing. M3–M6 add the REST API, webhooks, PDF/ZIP exports, visual themes, enterprise SSO/MFA, and MCP server. M7–M8 add the upgrade CLI, sequential BookStack rehearsal, full security audit, and release packaging.
