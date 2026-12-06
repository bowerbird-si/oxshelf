# 0004. M1 core wiki domain, permissions, auth, and view architecture

## Context

M0 established the BookStack `v26.09.3` 41-table MySQL/MariaDB baseline, composite-key read projections, and internal adapters (`oxshelf-lang`, `oxshelf-cache`, `oxshelf-mail`). M1 (`GIN-4906`) delivers the working core wiki: unified entity CRUD (`bookshelf`, `book`, `chapter`, `page`), `slug_history`, `/link/{id}`, `JointPermissionBuilder` and `PermissionApplicator`, drafts and revisions, standard `$2y$` authentication, roles, users, settings, recycle bin, `oxblade`-migrated core views with `oxblade-icons`, and BookStack's unmodified vanilla TypeScript/JS and Sass build.

## Decision

1. **Domain and authorization engine in `oxshelf-core`:**
   - All composite-key and soft-deleted tables (`entities`, `entity_container_data`, `entity_page_data`, `entity_permissions`, `joint_permissions`, `bookshelves_books`, `slug_history`, `deletions`, `page_revisions`, `roles`, `role_permissions`, `permission_role`, `users`, `role_user`, `settings`, `password_resets`, `email_confirmations`, `user_invites`, `activities`) live behind prefix-aware `sqlx` repositories and domain services in `oxshelf-core`.
   - `JointPermissionBuilder` materializes `(role_id, entity_type, entity_id, status, owner_id)` rows into `joint_permissions` matching BookStack `v26.09.3` exactly (`ImplicitDeny = 0`, `ImplicitAllow = 1`, `ExplicitDeny = 2`, `ExplicitAllow = 3`), walking `[page, chapter, book]` and stopping inheritance at the first fallback (`role_id = 0`) row. System `admin` always receives `ExplicitAllow`.
   - `PermissionApplicator` enforces both single-entity checks (`check_ownable_user_access`) and query-level visibility filters (`restrict_entity_query`, `restrict_drafts_on_page_query`, `restrict_entity_relation_query`, `restrict_page_relation_query`) using `MAX(status)` / `MAX(owner_id)` aggregation compatible with strict MySQL `ONLY_FULL_GROUP_BY`.
   - Every mutation that changes entity ownership, hierarchy, entity permissions, role grants, or soft-delete restoration updates `joint_permissions` transactionally or immediately afterward.
2. **HTML sanitization via `laravel-rust-purifier`:**
   - Page HTML and container HTML descriptions are sanitized through the published `laravel-rust-purifier` crate when content filtering is enabled (`APP_CONTENT_FILTERING`), with no private sanitizer fork inside `oxshelf`.
3. **Standard authentication and session security:**
   - Passwords verify and hash `$2y$` bcrypt hashes (`laravel::hash` / `bcrypt`), rejecting unusable `'!'` seed hashes and login attempts as the system `public` user.
   - Public guest access (`app-public` setting) maps unauthenticated visitors to the seeded `public` system user and `public` role; when disabled, wiki routes redirect to `<mount>/login` with strict same-origin intended-URL validation.
   - Sessions store opaque JSON payloads in `oxshelf-cache`'s `FileSessions` behind `HttpOnly`, `SameSite=Lax` cookies, regenerating session IDs on login, logout, and password changes. All state-changing web routes enforce CSRF verification before applying `_method` form overrides.
4. **Views, icons, locales, and unmodified BookStack front-end assets:**
   - Core BookStack views migrate to `.blade.html` via `oxblade` (`oxblade-cli`), rendering through `oxblade` / `oxblade-laravel` with `oxshelf-lang` catalogs and `oxblade-icons` over BookStack's SVG icons.
   - Front-end interactivity in `v1` uses BookStack's stock esbuild + Sass bundle (`public/dist/`) verbatim (no Oxwire) with per-request CSP nonces.
   - Any friction encountered in `oxblade`, `oxblade-icons`, or sibling `bowerbird-si` crates is filed upstream with the `found-by-oxshelf` label and pinned to the released fix before closing M1.

## Consequences

- Web routes (M1), editors and search (M2), REST API (M3), exports (M4), and MCP tools (M6) all share one authoritative permission and repository core in `oxshelf-core`.
- All 35 scenarios of BookStack's `tests/Permissions/Scenarios/` can be verified both directly in `oxshelf-core` integration tests and differentially against pinned BookStack `v26.09.3`.
- M1 delivers in four incremental pull requests: M1a (`oxshelf-core` domain, permissions, auth, settings, recycle bin), M1b (`oxblade` views, icons, locales, assets), M1c (HTTP routes, middleware, controllers, web CRUD), and M1d (differential permissions harness, threat-model expansion, and security audit).
