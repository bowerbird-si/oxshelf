# ADR 0011: M7 Maintenance CLI, Utility Routes, Upgrade Rehearsal, Fuzzing, and Security Audit

- **Status:** Accepted
- **Date:** 2026-12-08
- **Linear:** GIN-4912 (parent GIN-4903)

## Context

OxShelf M1–M6 implement the full BookStack `v26.09.3` wiki, editors, search, media, REST API, webhooks, notifications, exports/imports, visual themes, enterprise SSO + MFA, and the OAuth 2.1 MCP server. Before v1 packaging and release (M8), operators migrating from PHP BookStack or running OxShelf in production require:

1. **All 16 `bookstack:*` maintenance commands** matching BookStack `v26.09.3` (`app/Console/Commands/*.php`), plus an explicit one-way upgrade assistant **`oxshelf:migrate-from-bookstack`** (MySQL/MariaDB only in v1, matching BookStack; PostgreSQL and SQLite move to v2).
2. **Full BookStack parity on the 5 public utility/meta routes:** `GET /status`, `GET /robots.txt`, `GET /manifest.json`, `GET /opensearch.xml`, and `GET /licenses` (replacing M1's placeholder stubs).
3. **A realistic, sequential PHP BookStack `v26.09.3` → OxShelf upgrade rehearsal** exercising `DB_TABLE_PREFIX`, overlapping numeric entity IDs across entity types, non-UTC `APP_TIMEZONE`, `local_secure_restricted` images on disk, legacy Laravel-encrypted `mfa_values` rows upgrading one-way to `oxshelf-mfa:v1:`, legacy `$2y$` passwords, `access-api` → `access-mcp` one-time seeding, restricted permissions, search/references, and MCP OAuth.
4. **Committed fuzz targets and seed corpora** covering every untrusted input parser (`fuzz/fuzz_targets/*.rs`, `fuzz/corpus/*`) replayed in CI.
5. **An independent Codex `gpt-6.2-astra` (`xhigh`) security audit** covering M7 and the full M0–M7 attack surface against `design/threat-model.md` (T1–T35).

## Decisions

### 1. Staged PR plan

| Stage | PR scope |
| --- | --- |
| `M7a` | ADR 0011, SPEC M7, threat model T32–T35; BookStack-parity `/status`, `/robots.txt`, `/manifest.json`, `/opensearch.xml`, `/licenses`; all 16 `bookstack:*` CLI commands; `oxshelf:migrate-from-bookstack` (`--dry-run` default, `--apply`, `--json`, `--rebuild-indexes`); live MySQL/MariaDB CLI + HTTP test suite |
| `M7b` | Realistic sequential PHP BookStack `v26.09.3` → OxShelf upgrade rehearsal (`conformance/bookstack/rehearse-upgrade.sh` + PHP seeder + deterministic CI rehearsal test `crates/oxshelf/tests/m7_upgrade_rehearsal_mysql.rs`); standalone `fuzz/` crate with 10 libFuzzer targets + committed seed corpora + CI corpus replay tests; independent Codex `gpt-6.2-astra` (`xhigh`) full security audit & hardening |

Existing CLI commands (`serve`, `migrate`, `reindex-search`, `theme-migrate --preflight [path] [--json]`) remain backward-compatible aliases alongside the full `bookstack:*` and `oxshelf:*` command surface.

### 2. Deliberate hardening on the 16 `bookstack:*` CLI commands

Every command honors `DB_TABLE_PREFIX`, uses parameterized SQL for all values, validates flags strictly, supports non-interactive automation (`-n`/`--no-interaction`, `-f`/`--force` where destructive), and preserves M5/M6 security invariants:

| Command | BookStack `v26.09.3` behavior & OxShelf hardening |
| --- | --- |
| `bookstack:assign-sort-rule` | Lists sort rules when ID is `0`/omitted; targets `--all-books`, `--books-without-sort`, or `--books-with-sort=<id>`; confirms before applying unless `-n`/`--no-interaction` or `-f`/`--force`; updates `sort_rule_id` and runs `BookSorter::run_book_auto_sort` in chunks. |
| `bookstack:cleanup-images` | Dry-run by default (`-f`/`--force` deletes, `-a`/`--all` ignores revision usage, `-v`/`--verbose` lists paths). Deletes unused `gallery` and `drawio` images and unreferenced `user` avatars, but never `system`, `cover_book`, or `cover_bookshelf` images. Checks numeric draw.io IDs as well as storage basenames. Deletes files before rows so storage errors can be retried. |
| `bookstack:clear-activity` | Uses transactional `DELETE FROM {prefix}activities` (not `TRUNCATE TABLE`), because `{prefix}mcp_activity_attributions` holds an `ON DELETE CASCADE` foreign key to `activities(id)` that causes MySQL/MariaDB `ERROR 1701` on `TRUNCATE`. |
| `bookstack:clear-revisions` | Deletes `type = 'version'` (or `IN ('version', 'update_draft')` with `-a`/`--all`), cascading cleanly to `{prefix}mcp_revision_attributions`. |
| `bookstack:clear-views` | Clears `{prefix}views` (`DELETE FROM {prefix}views`). |
| `bookstack:copy-shelf-permissions` | Requires `-a`/`--all` or `-s`/`--slug=<slug>`; confirms on `--all` unless `-n`/`--no-interaction`; cascades shelf entity permissions to child books and rebuilds `joint_permissions`. |
| `bookstack:create-admin` | Supports `--email=`, `--name=`, `--password=`, `--external-auth-id=`, `--generate-password`, `--initial`. **Hardening:** enforces the shared password rule of at least eight Unicode characters, at most 71 UTF-8 bytes, and no NUL, recognizes both BookStack's seed administrator and OxShelf's seed administrator (`password = '!'`) for `--initial`, returns exit code `2` when a non-default admin already exists under `--initial`, and hides interactive password input on Unix terminals. External-ID-only accounts receive an undisclosed random bcrypt password. A generated password is printed only when `--generate-password` is requested. |
| `bookstack:delete-users` | Confirms unless `-f`/`--force` or `-n`/`--no-interaction`; deletes every non-system user (`system_name IS NULL`) lacking the `admin` system role using `Repository`'s full transactional deletion path (preserving `public` and all admins, revoking deleted users' MCP grants). |
| `bookstack:install-module` | Accepts a local `.zip` path or `https://` URL (`http://` rejected unless explicitly loopback in tests; remote fetches go through DNS-pinned `SsrUrlValidator` with size/timeout caps). **Hardening:** validates archive entries against Zip Slip (`..`, absolute paths, backslashes, NUL), symlinks, entry-count and streaming decompressed byte budgets; validates `bookstack-module.json`; installs atomically into confined `themes/<APP_THEME>/modules/<slug>` (`O_NOFOLLOW`); warns explicitly if the archive contains PHP-only `functions.php` or `.blade.php` files that OxShelf does not execute. Supports `--replace` / `--alongside` for non-interactive collisions. |
| `bookstack:refresh-avatar` | Dry-run by default (`-f`/`--force` applies); targets `--id=`, `--email=`, `--users-without-avatars`, or `-a`/`--all`. **Hardening:** uses configured `AVATAR_URL` (requires `AVATAR_FETCH` / non-false `AVATAR_URL`, rejecting disabled/empty configs), fetches via DNS-pinned `SsrUrlValidator`, decodes/validates via `laravel-rust-image`, replaces the user's avatar image atomically. If old-file removal fails after activation, the command reports the successful update and retains the old row for `bookstack:cleanup-images --force`. |
| `bookstack:regenerate-permissions` | Runs `JointPermissionBuilder::rebuild_for_all` (accepting optional `--database=` validated against configured connection name). |
| `bookstack:regenerate-references` | Runs `ReferenceStore::update_for_all` across all non-deleted entities (accepting optional `--database=`). |
| `bookstack:regenerate-search` | Runs `SearchIndex::backfill` across all entity types with progress output (accepting optional `--database=`). |
| `bookstack:reset-mfa` | Targets `--id=` or `--email=`; confirms unless `-f`/`--force` or `-n`/`--no-interaction`. **Hardening:** delegates to the exact domain-locked `reset_user_mfa` transaction (`lock_domain` → `users FOR UPDATE` → administrator guard → increment `user:{id}:security_epoch` → delete `mfa_values` and sessions → revoke active MCP grants → record `user_mfa_reset`), matching web admin MFA reset so in-flight browser sessions, pending MFA enrollments, and MCP grants cannot survive a CLI reset. |
| `bookstack:update-url` | Takes `<oldUrl>` `<newUrl>` (both must be full HTTP(S) URLs without raw quotes, backslashes, whitespace, or control characters), confirms twice unless `-f`/`--force` or `-n`/`--no-interaction`. **Hardening:** uses bound SQL parameters (`REPLACE(col, ?, ?)`) — never raw string interpolation — for plain fields across the seven affected tables. For JSON settings, replaces decoded string values and re-encodes valid JSON. Honors `DB_TABLE_PREFIX` and warns if `APP_URL` still differs. |
| `bookstack:db-utf8mb4` | Outputs SQL statements to convert tables to `utf8mb4` / `utf8mb4_unicode_ci` with properly backtick-escaped identifiers. **Hardening:** preserves binary exact-byte collations required by OxShelf M5/M6 — immediately follows `{prefix}users` conversion with `ALTER TABLE ... MODIFY COLUMN external_auth_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT ''`, and excludes OxShelf's additive `mcp_*` tables (whose columns require `utf8mb4_nopad_bin` / `utf8mb4_0900_bin` and are already `utf8mb4`) so running the generated script cannot weaken OAuth or external-ID byte matching. |

### 3. `oxshelf:migrate-from-bookstack` (MySQL/MariaDB only in v1)

- **Engine scope:** Supports MySQL 8.0+ and MariaDB 10.6+ (matching BookStack `v26.09.3`). Rejects unsupported `DB_CONNECTION` drivers (`pgsql`, `sqlite`, etc.) with a clear diagnostic noting PostgreSQL/SQLite support is planned for v2.
- **Safe read-only default (`--dry-run`):** By default (or with `--dry-run`), makes **zero writes** to the database or filesystem and outputs a structured report (human-readable or `--json`):
  1. Engine version, availability of `utf8mb4_nopad_bin` (MariaDB) or `utf8mb4_0900_bin` (MySQL), `DB_TABLE_PREFIX`, BookStack 41-table + 103-migration baseline check, and `users.external_auth_id` `utf8mb4_bin` collation check.
  2. `mfa_values` inspection (T19/SPEC deferred requirement): counts of **legacy BookStack Laravel-encrypted rows**, **OxShelf `v1` rows**, and **unreadable/corrupt rows** (verifying `APP_KEY` decryption capability without ever logging secrets, warning if legacy rows exist while `APP_KEY` is missing or mismatched).
  3. Additive OxShelf migration status (`{prefix}oxshelf_migrations` pending vs already applied, and exact list of roles holding `access-api` that will receive `access-mcp` once on first upgrade).
  4. Storage mode (`STORAGE_TYPE`, `STORAGE_IMAGE_TYPE`, `STORAGE_ATTACHMENT_TYPE`) and `local_secure_restricted` directory readiness + count of restricted image rows.
  5. Active `APP_THEME` static preflight summary (reusing `theme_migrate` read-only scanner for `.blade.php`, `functions.php`, `@php`, PHP `lang/**/*.php`, and symlinks).
- **One-way execution (`--apply`):** Requires a supported engine version, the MCP binary collation, and a matching BookStack baseline before writing. Executes `schema::migrate_oxshelf` idempotently (installing `{prefix}oxshelf_migrations`, OAuth 2.1 + attribution tables, and one-time `access-mcp` role seeding without altering BookStack's 41 tables or 103-row `migrations` ledger), optionally runs `--rebuild-indexes` (`joint_permissions`, `references`, `search_terms`), and reports the post-upgrade state. Re-running `--apply` is a safe no-op that preserves later admin revocations of `access-mcp`.

### 4. Utility & metadata HTTP endpoints

| Route | Behavior & security contract |
| --- | --- |
| `GET /status` | Checks live DB (`SELECT COUNT(*) FROM {prefix}migrations` > 0), cache (bounded put and pull of an ephemeral random key under `status_probe`), and session store (write + read + delete an ephemeral health-check session ID in `FileSessions` without sending a `Set-Cookie` header or leaving a stray session file). Returns JSON `{"database": bool, "cache": bool, "session": bool}` with HTTP `200` when all three are `true` and `500` otherwise, `Cache-Control: no-store`, leaking no error strings or stack traces. |
| `GET /robots.txt` | `Content-Type: text/plain; charset=utf-8`. Honors `ALLOW_ROBOTS` (`true` → `Disallow:`, `false` → `Disallow: /`); when unset, falls back to `app-public` setting (`true` → allow, `false` → disallow). |
| `GET /manifest.json` | Matches `PwaManifestBuilder`: returns `name`, `short_name`, `start_url` (`./`), `scope` (`<mount>/`), `display` (`standalone`), `background_color` (`#111111` in dark mode else `#F2F2F2`), `description`, `theme_color` (`app-color-dark` / `app-color`), `launch_handler: {"client_mode": "focus-existing"}`, `orientation: "any"`, and the 6 icons (`32`, `64`, `128`, `180`, `256`, `favicon.ico` honoring `app-icon*` settings and `<mount>`). Runs without starting or mutating a session. Dark mode uses `APP_DEFAULT_DARK_MODE` (default `false`). |
| `GET /opensearch.xml` | `Content-Type: application/opensearchdescription+xml; charset=utf-8`. Renders valid XML with XML-escaped `ShortName` truncated to 16 display columns by BookStack’s `mb_strimwidth` rule, localized `common.opensearch_description`, the 5 PNG icon sizes, search template `<APP_URL>/search?term={searchTerms}`, and self template `<APP_URL>/opensearch.xml`. |
| `GET /licenses` | Renders a full HTML licenses page (`layouts.simple` / CSP-nonce safe) displaying OxShelf's MIT license, BookStack's MIT license and trademark notice, third-party Rust crate license notice, and BookStack's bundled JS/editor/icon licenses (`lexical`, `tinymce`, `bookstack-dist-js`, `material-icons`), loaded via confined `O_NOFOLLOW` reads. |

### 5. Realistic upgrade rehearsal, fuzzing, and security audit (`M7b`)

- **Sequential PHP BookStack → OxShelf upgrade rehearsal:**
  - `conformance/bookstack/rehearse-upgrade.sh` boots a real `oxshelf-bookstack-oracle:v26.09.3` PHP container against a disposable MariaDB/MySQL instance, migrates and seeds a realistic BookStack database with custom `DB_TABLE_PREFIX`, overlapping IDs (`bookshelf/book/chapter/page` all sharing ID `1`), non-UTC timezone (`Europe/Amsterdam`), `local_secure_restricted` image files on disk, real Laravel `encrypt()` TOTP + backup-code `mfa_values` rows, `$2y$` user passwords, `access-api` role, restricted entity permissions, comments, tags, references, and attachments; then executes `oxshelf oxshelf:migrate-from-bookstack --dry-run` → `--apply` and verifies live OxShelf HTTP behavior (login, legacy MFA verification + one-way `v1` rewrite, `local_secure_restricted` 200/404 enforcement, permission boundaries, search, REST API, and MCP OAuth).
  - `crates/oxshelf/tests/m7_upgrade_rehearsal_mysql.rs` reproduces the entire BookStack-seeded upgrade sequence deterministically in standard `cargo test --workspace` so GitHub Actions CI runs it on MySQL 8.4 on every PR.
- **Fuzz targets & committed corpora (`fuzz/`):**
  - Separate Cargo workspace in `fuzz/` (outside workspace `members`, matching `package-kit` convention) with 10 `libfuzzer-sys` targets covering every untrusted parser boundary:
    1. `mfa_legacy_envelope`
    2. `search_options`
    3. `page_includes`
    4. `cross_links`
    5. `zip_import_reader`
    6. `http_range_mime`
    7. `listing_query`
    8. `ssr_url_validator`
    9. `group_sync_matching`
    10. `url_mount_confinement`
  - Seed corpora committed under `fuzz/corpus/<target>/`, smoke-fuzzed with `cargo +nightly fuzz`, and replayed deterministically in CI via `crates/oxshelf-core/tests/fuzz_corpora.rs`.
- **Independent security audit:** Full read-only review by **Codex `gpt-6.2-astra` (`xhigh`)** covering M7 and cross-cutting M0–M7 invariants until **PASS**.

## Consequences

- Operators gain drop-in parity for all 16 BookStack administrative CLI commands, an explicit dry-run/apply migration assistant with legacy MFA inspection, and full BookStack utility/meta endpoints.
- Destructive and security-sensitive CLI commands (`reset-mfa`, `clear-activity`, `install-module`, `refresh-avatar`, `update-url`, `db-utf8mb4`, `create-admin`) enforce OxShelf's M5/M6 transactional, SSRF, Zip-Slip, and collation invariants rather than reproducing BookStack's weaker PHP shortcuts.
- Every untrusted parser has a committed fuzz target and CI corpus replay test, and the upgrade path from real PHP BookStack `v26.09.3` is proven end-to-end before v1 release.
