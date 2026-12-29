# Changelog

All notable changes to this package. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow the package standards'
versioning rules: while the version is `0.x`, a minor release may break, a patch never does.

## [Unreleased]

## [0.7.1] - 2026-12-30

### Fixed

- limit XML namespace declarations

## [0.7.0] - 2026-12-28

Requires `laravel-rust` 0.7 and `oxblade` 0.9.

### Changed

- **Breaking:** Update framework, template, and ecosystem dependencies across the workspace and fuzz
  manifests to Laravel for Rust `0.7` (`laravel-rust` 0.7, `oxblade` 0.9, `oxblade-basecoat` 0.6,
  `oxblade-icons` 0.8, `laravel-rust-mcp-oauth` 0.6, `laravel-rust-image` 0.6,
  `laravel-rust-oidc-core` 0.6, `laravel-rust-pdf-core` 0.6, `laravel-rust-purifier` 0.5,
  `laravel-rust-htmldiff` 0.5, `laravel-rust-html-to-markdown` 0.5, `laravel-rust-format-core` 0.5,
  `laravel-rust-markdown-core` 0.5, `laravel-rust-qrcode-core` 0.5, `laravel-rust-google2fa-core` 0.5,
  `laravel-rust-ldap-core` 0.5, `laravel-rust-saml2-core` 0.5,
  `laravel-rust-socialite-providers-core` 0.5, and `laravel-rust-yaml-core` 0.3). Public library
  APIs now re-export and accept `laravel-rust` 0.7, `oxblade` 0.9, and the updated dependency types.

### Migration from 0.6

For standalone `oxshelf` binary deployments, install `oxshelf` `0.7.0` directly (`cargo install --locked oxshelf@0.7`
or GitHub Releases archives). No new database migrations are added in `0.7.0`.

If you depend on `oxshelf` or `oxshelf-core` as a Rust library, update `laravel-rust`, `oxblade`, and
`oxshelf` together:

Before:

```toml
[dependencies]
laravel-rust = "0.5"
oxblade = "0.8"
oxshelf = "0.6"
```

After:

```toml
[dependencies]
laravel-rust = "0.7"
oxblade = "0.9"
oxshelf = "0.7"
```

## [0.6.0] - 2026-12-24

Requires `laravel-rust` 0.5 and `oxblade` 0.8.

### Changed

- **Breaking:** Update framework, template, and ecosystem dependencies across the workspace and fuzz
  manifests to Laravel for Rust `0.5` (`laravel-rust` 0.5, `oxblade` 0.8, `oxblade-basecoat` 0.5,
  `oxblade-icons` 0.7, `laravel-rust-mcp-oauth` 0.5, `laravel-rust-image` 0.5,
  `laravel-rust-oidc-core` 0.5, `laravel-rust-pdf-core` 0.5, `laravel-rust-purifier` 0.4,
  `laravel-rust-htmldiff` 0.4, `laravel-rust-html-to-markdown` 0.4, `laravel-rust-format-core` 0.4,
  `laravel-rust-markdown-core` 0.4, `laravel-rust-qrcode-core` 0.4, `laravel-rust-google2fa-core` 0.4,
  `laravel-rust-ldap-core` 0.4, `laravel-rust-saml2-core` 0.4,
  `laravel-rust-socialite-providers-core` 0.4, and `laravel-rust-yaml-core` 0.2). Public library
  APIs now re-export and accept `laravel-rust` 0.5, `oxblade` 0.8, and the updated dependency types.
- Note in `README.md`, `docs/getting-started.md`, and `docs/cli-and-operations.md` that the GHCR
  container image is not publicly pullable yet (#65) and direct users to crates.io, GitHub Releases
  archives, or source builds until visibility is public.

### Migration from 0.5

For standalone `oxshelf` binary deployments, install `oxshelf` `0.6.0` directly (`cargo install --locked oxshelf@0.6`
or GitHub Releases archives). No new database migrations are added in `0.6.0`.

If you depend on `oxshelf` or `oxshelf-core` as a Rust library, update `laravel-rust`, `oxblade`, and
`oxshelf` together:

Before:

```toml
[dependencies]
laravel-rust = "0.4"
oxblade = "0.7"
oxshelf = "0.5"
```

After:

```toml
[dependencies]
laravel-rust = "0.5"
oxblade = "0.8"
oxshelf = "0.6"
```

## [0.5.0] - 2026-12-22

### Changed

- **Breaking:** `oxshelf_core::mirror::apply::Options` is now `#[non_exhaustive]` with `Options::new()`
  and builder setters (`with_id_key`, `with_files_url`, `with_images_url`,
  `with_allow_restricted_removal`, `with_dry_run`, and `with_skip_oversized`) so future mirror options
  can be added without breaking semver (#62).

### Added

- **Larger wiki pages and tables in the HTML sanitizer (#58):** updated `laravel-rust-purifier` to
  `0.3.1` and configured an explicit whole-page `ResourceLimits` budget (`2 MiB` bytes, `131,072` HTML
  nodes, `262,144` markup openers, `131,072` total attributes; `128` per-tag attributes and `128`
  nesting depth unchanged). Long wiki pages and large reference tables now sanitize in a single HTML5
  pass across the editor, REST API, MCP server, and Markdown folder mirror, reading back byte for byte.
- **Skip oversized pages in `mirror:markdown` (#62):** added `--skip-oversized` (and
  `Options::with_skip_oversized`) to leave Markdown pages over the HTML sanitizer limits out of a mirror
  run instead of stopping it. Earlier mirrored copies of skipped oversized pages are removed like deleted
  files (still obeying `--allow-restricted-removal`), each skipped page is listed in the report as
  `Warning::Oversized` (`OversizedPage`) with its path, measured size, and the limit it met, and links to
  skipped oversized pages keep their text, lose their target, and are reported as `LinkKind::Skipped`.
  Stopping the run remains the default.

### Migration from 0.4

If you construct `oxshelf_core::mirror::apply::Options` from Rust code, use `Options::default()` with
builder setters instead of a struct literal.

Before:

```rust
use oxshelf_core::mirror::apply::Options;

let options = Options {
    id_key: "slug",
    dry_run: true,
    ..Options::default()
};
```

After:

```rust
use oxshelf_core::mirror::apply::Options;

let options = Options::default()
    .with_id_key("slug")
    .with_dry_run(true);
```

## [0.4.1] - 2026-12-22

### Fixed

- **Maintenance clear commands now take the domain lock (#59):** `bookstack:clear-activity`,
  `bookstack:clear-views`, and `bookstack:clear-revisions` now open a domain-locked transaction via
  `Repository::begin_domain_transaction` so they serialize with editor saves, revision restores, and
  Markdown folder mirror runs on PostgreSQL, MySQL, and MariaDB.
- **Link rewrites no longer store pages past sanitizer limits (#61):** `ReferenceUpdater` validates
  rewritten page and container HTML against the HTML sanitizer when content filtering is enabled and
  leaves a near-limit referring page untouched (relying on slug history to keep existing links working)
  rather than saving HTML that readers would refuse.
- **Mirror dry runs report phase-one and phase-two oversized pages together (#63):** when phase-one
  rendering finds source errors, `oxshelf mirror:markdown` still runs phase-two link rewriting over valid
  files (treating links to failed files as unresolved) so one run lists every page over the sanitizer
  limits, including pages pushed over only after link rewriting.
- **Consistent sanitizer serialization across transport markers (#57):** transport mode is now triggered
  only by real `div[drawio-diagram]`, `input[type=checkbox]`, or spoofed `data-oxshelf-diagram` /
  `data-oxshelf-checkbox` element attributes (never plain or entity-decoded text), and restores only
  those markers directly on purifier output so stored and read HTML always agree byte for byte.
- **Leading blank lines preserved in `<pre>` blocks across reader and API (#60):** exported the shared
  `oxshelf_core::entities::restore_initial_line_feeds` helper and applied it before serialization across
  the page reader heading projection, knowledge-graph projection, page includes (`render_fragment` and
  `repair_ids`), HTML link rewrites, and legacy HTML filtering.
- **MariaDB domain-lock test stability (#56):** `m2c_http::web_image_editor_reloads_revoked_grants_under_domain_lock`
  now matches the worker connection's exact `CONNECTION_ID()` instead of relying on MySQL-specific
  `information_schema.processlist.INFO` parameter formatting.
- The getting-started and operations guides now name the current container image (#66).

## [0.4.0] - 2026-12-20

### Changed

- **Breaking:** the database gets two new tables. There is no way back to 0.3.x on an upgraded database:
  OxShelf 0.3.x refuses to start on it. Take a database backup before upgrading.

### Added

- **Markdown folder mirror:** `oxshelf mirror:markdown <folder> --book=<slug>` makes a book match a local
  folder of Markdown files, one way: first-level folders become chapters, deeper folders become folder pages
  with sub-pages, YAML front matter sets names, tags, workflow status and front matter, and relative links and
  GitHub-style heading anchors resolve to the mirrored pages. A page keeps its ID, and so its comments and its
  own permissions, when its file is renamed or moved and either has an `id` in its front matter or keeps
  exactly the same content, provided no other unmatched file or page has that content; a chapter keeps its ID
  when its folder is renamed and more than half of the new folder's files that the mirror recognises from
  earlier runs came from the old folder, provided no other new folder does the same. A run over unchanged
  files writes nothing; every run reports what changed and the links it could not resolve, applies in one
  transaction or not at all, and exits with 3 when the run finished and anything it changed is saved, but its
  report could not be written. `--dry-run` previews a run, `mirror:detach` makes the book editable again. A
  page over the HTML sanitizer's limits (1 MiB or 8,192 HTML nodes, as for any page) stops the run;
  `--dry-run` lists such pages with their size first. Larger pages are tracked in
  [#58](https://github.com/bowerbird-si/oxshelf/issues/58). Mirrored pages and chapters are read-only in the
  web UI, the REST API (HTTP 409) and the MCP server. See [Markdown folder mirror](docs/markdown-mirror.md).
- Added the `oxshelf_mirrors` and `oxshelf_mirror_entries` tables (additive migration
  `2026_12_19_000001_create_markdown_mirror_tables`), copied and verified by `oxshelf migrate-db`.
- Added the `mirror_front_matter` and `mirror_document` fuzz targets with committed
  corpora.

### Fixed

- Pages with checkboxes, diagrams or `data-oxshelf-` attributes no longer lose blank lines at the start of a
  code block (`<pre>` or `<listing>`) when they are saved. Pages that 0.3.1 stored read back with the same
  text; blank lines lost before the upgrade do not come back. The reader and the API's rendered HTML can still
  drop the first blank line of a code block, as before
  ([#60](https://github.com/bowerbird-si/oxshelf/issues/60)).

### Migration from 0.3

1. Back up the database.
2. Install 0.4.0 and start it, or run `oxshelf migrate`: the two tables are created.
3. To return to 0.3.x, restore the backup. OxShelf 0.3.x refuses a database that 0.4.0 has migrated.

## [0.3.2] - 2026-12-19

### Added

- **GitHub sign-in limited to members of GitHub organizations:**
  - `GITHUB_ALLOWED_ORGS` takes `<name>:<id>` pairs. GitHub sign-in, linking and registration then need an
    active membership, as member or owner, in one of the listed organizations. OxShelf checks it with
    GitHub at every sign-in, refuses anything GitHub doesn't clearly confirm, and records each refusal as an
    `auth_login_refused` audit entry.
  - New accounts take GitHub's one primary, verified email address.
  - Sessions end `GITHUB_ORG_RECHECK_MINUTES` (default 480) after their check.
  - BookStack has no such feature. See
    [GitHub sign-in for an organization](docs/github-sign-in.md).
- **GitHub as the only sign-in:**
  - `GITHUB_LOGIN_ONLY=true` shows only GitHub on the login page and closes the password form, password
    reset, registration and invitations with `404`.
  - `AUTH_AUTO_INITIATE=true` then sends `/login` straight to GitHub.
  - `oxshelf:sign-in-code` gives an operator a one-time, 15-minute code for `/login/code` when GitHub
    can't be used.
  - The mode refuses to start while BookStack's seeded administrator account still accepts its
    default password.

### Changed

- Every password write (a reset, an accepted invitation, an administrator replacing it,
  `bookstack:create-admin --initial`, a member changing their own) now advances the account's security
  epoch, which also revokes outstanding sign-in codes. Other sessions already ended on a password change;
  the session that made the change stays signed in.

## [0.3.1] - 2026-12-18

### Added

- **Self-service MCP setup UI and discoverability:** Added an **MCP Server & Connections** setup
  panel on `/my-account/auth#mcp-connections` showing the canonical MCP server URL with one-click
  copy, copy-ready setup tabs for Claude Code, Codex, Cursor, VS Code, and OAuth 2.1
  discovery/scope details, plus live `access-mcp` role-permission status. Added **MCP Server**
  navigation links in the top-right account menu, Account sidebar, and `Cmd+K` command palette
  whenever `MCP_ENABLED=true`.

## [0.3.0] - 2026-12-17

### Migration notes

- **Framework and crate upgrade:** Upgraded to `laravel-rust` 0.4, `oxblade` 0.7, `oxblade-basecoat`
  0.4, `oxblade-icons` 0.6, `laravel-rust-mcp-oauth` 0.4, `laravel-rust-htmldiff` 0.3,
  `laravel-rust-purifier` 0.3, `laravel-rust-html-to-markdown` 0.3, and `laravel-rust-image` 0.4.
- **Inertia.js v3 + Vue 3 UI replacing OxWire:** Removed the `oxwire` dependency, `/wire/*`
  endpoints, and `storage/framework/oxwire-tmp`. All interactive web pages now render via
  Inertia.js v3 + Vue 3 + Reka UI + Tailwind CSS v4 with same-origin CSRF-protected `/ajax/ui/*`
  endpoints. Existing databases, REST API routes, MCP server, CLI commands, and exports remain
  compatible; custom Blade visual themes continue to render for exports, emails, and standalone
  views.

### Added

- **Unified Inertia.js v3 + Vue 3 + Reka UI web interface:** Rewrote every wiki, reader, library,
  knowledge graph, search, tags, favourites, imports, user/account settings, administration,
  webhooks, duplicates, maintenance, recycle bin, auth, MFA, and MCP OAuth consent screen in Vue 3
  with Reka UI primitives, Tailwind CSS v4 tokens, self-hosted Geist fonts, dark mode without FOUC,
  and session/CSP-bound Inertia asset versioning (`409 Conflict` + `X-Inertia-Location` hard
  reloads on policy or account transitions).
- **TipTap v3 block editor and CodeMirror 6 Markdown workspace:** Added custom Vue node views
  (syntax-highlighted code blocks, callouts, collapsible details, Mermaid diagrams, images,
  drawings, and task lists), slash command menu (`/`), wikilink picker (`[[`), user mention picker
  (`@`), floating bubble menu, table toolbar, media gallery picker, page inspector sheet, and
  full conflict recovery and lossy conversion guards.
- **Threaded comments UI:** Rebuilt page comments with nested replies, Markdown write/preview tabs,
  `@mention` autocomplete, inline editing, archiving, and direct comment anchor links.

### Fixed

- **Strict-CSP nonce compliance and subpath mount fidelity:** Propagated per-request CSP nonces to
  Reka UI, TipTap v3 (`injectNonce`), and CodeMirror 6 so the full web app and editor run with zero
  CSP violations even under nonce-only `style-src 'self' 'nonce-...'`; fixed subpath mount prefixes
  on `/settings/duplicates` pair links and `/api-tokens/{id}/create` back links; fixed
  `/shelves?tab=books`, `/books?status=...` URL filter initialization, library sort preferences,
  pointer/keyboard hover previews, and the `/settings/maintenance` dry-run image cleanup warning.

## [0.2.3] - 2026-12-14

### Changed

- **Admin panel and block/Markdown editor UI:** Styled all settings and administration screens
  (navigation, cards, forms, toggles, tables, and responsive layouts) in the v2 stylesheet and
  redesigned the inline Tiptap block and CodeMirror 6 Markdown editor layout, sticky toolbar,
  status bar, and keyboard-shortcut handling (`Mod+Enter` publish and `Escape` cancel).
- **Documentation wording and accuracy:** Reworded the Socialite provider email row in
  `docs/migrating-from-php.md` to describe OxShelf behavior neutrally, aligned search, webhook,
  cutover, and security guides with the implementation, and added multi-engine live database and
  strict-CSP Chromium CI workflows.

### Fixed

- **Database durability, PostgreSQL queries, and offline cutover (`migrate-db`):** Fixed
  PostgreSQL boolean comparisons (`external = false`) in permanent deletion and attachment cleanup
  jobs; serialized ZIP import staging and deletion under the domain lock to prevent premature
  archive loss on uncertain commits; ran MySQL/MariaDB `SHOW CREATE TABLE` via unprepared SQL;
  avoided `COALESCE(MAX(id), 0)` decimal widening on `BIGINT UNSIGNED`; preserved uncalled
  PostgreSQL sequence restarts; added `AUTOINCREMENT` to SQLite v2 ID tables and restricted SQLite
  identity detection to integer columns.
- **Draft preservation, stale-draft recovery, and canonical document storage:** Added atomic
  revision- and generation-checked stale-draft rebasing (`POST /ajax/pages/{id}/doc-draft-rebase`)
  that preserves Blocks, raw Markdown, and raw HTML drafts without deleting the durable copy; kept
  pre-existing and checked unpublished Markdown drafts under generation protection; serialized
  stale drawing recovery snapshots in wire format; and kept canonical document storage and ZIP
  export page-link remapping (using `pulldown-cmark` code-range skipping) consistent across imports
  and copies.
- **Knowledge graph, OxWire state, hybrid search, digests, and OpenAPI:** Preserved stashed
  top-level comment drafts across nested reply/edit saves, hardened wikilink resolution and hover
  preview ETags, enforced snapshot-consistent hybrid search scoring and pgvector rebuilds,
  tightened watch digest and webhook delivery edge cases, and aligned OpenAPI schemas with live
  route validation.

## [0.2.2] - 2026-12-13

### Changed

- **Migration guide wording:** Simplified the `mfa_values` PHP column in `docs/migrating-from-php.md` to describe Laravel AES-256-CBC encrypted values neutrally.

## [0.2.1] - 2026-12-11

### Added

- **Optional zero-delta RRF hybrid search and near-duplicate detection:** Added opt-in semantic
  embeddings (`EMBEDDINGS_PROVIDER=ollama|openai_compatible`, disabled by default with zero
  outbound network traffic), heading-section chunking in `oxshelf_page_embeddings`, automatic
  PostgreSQL `pgvector` mirroring (`oxshelf_page_embeddings_pgv`) when the `vector` extension is
  installed, dedicated embeddings egress isolation (`EMBEDDINGS_ALLOW_INTERNAL`,
  `EMBEDDINGS_ALLOW_INSECURE_HTTP`, no redirects), page-level Reciprocal Rank Fusion across
  `/search`, `Cmd+K`, and MCP `search_wiki`, the `oxshelf search:reindex-embeddings` CLI command,
  and the permission-filtered `/settings/duplicates` admin report.
- **OpenAPI 3.1, strict-CSP Scalar reference, signed webhooks, and watch digests:** Added generated
  OpenAPI 3.1 (`GET /api/openapi.json`) and a self-hosted strict-CSP Scalar reference at
  `GET /api/reference` alongside legacy `/api/docs`; HMAC-SHA256 outbound webhook signing
  (`X-OxShelf-Delivery`, `X-OxShelf-Signature`) with zero-downtime key rotation, AEAD-encrypted
  one-time secret reveals, cross-origin redirect blocking, retry tuning, bounded delivery logs, and
  a reactive OxWire delivery inspector; and hourly/daily batched watch digests
  (`oxshelf notifications:send-digests`) with send-time permission re-verification and crash-safe
  `claim_ts`-fenced leases.
- **Complete v2 documentation and end-to-end rehearsals:** Added five new operator and user guides
  (`docs/editor-and-authoring.md`, `docs/knowledge-graph.md`, `docs/hybrid-search.md`,
  `docs/webhooks-and-digests.md`, `docs/multi-database.md`), refreshed all existing guides, added
  PostgreSQL alongside MySQL in CI (`kit.toml`), and added end-to-end BookStack MySQL-to-SQLite and
  MySQL-to-PostgreSQL cutover, OxShelf v0.1.1-to-v2 `access-mcp` revocation, and permission-filtered
  BookStack ZIP export rehearsals.

### Fixed

- **Hardening across embeddings, webhooks, digests, and cutover:** Serialized `pgvector` mirror
  rebuilds under the domain lock, fetched portable embedding scans in consistent per-page snapshots,
  enforced fail-closed validation on any non-NULL webhook secret ciphertext and atomic delivery
  bookkeeping, verified one-time webhook reveals against the live primary secret, fenced watch
  digest completion and lease release on exact microsecond `claim_ts`, and modeled conditional
  `required_if` OpenAPI 3.1 validation schemas accurately.

## [0.2.0] - 2026-12-11

### Added

- **Multi-database support and offline cutover (`oxshelf migrate-db`):** Added native PostgreSQL
  and SQLite (WAL + busy timeout) database backends alongside MySQL 8.0+ and MariaDB 10.6+,
  preserving exact-byte collations across engines, plus checksum-verified offline database cutover
  with `--confirm-offline-source`, `--verify`, `--verify-only`, and `--abort-cleanup`.
- **Strict-CSP v2 shell on `oxblade-basecoat` and `oxwire`:** Added a high-density reading and
  navigation shell with dark mode, `Cmd+K` command palette, reactive sidebar navigation tree, dense
  library filtering/sorting/bulk actions, reactive page comments, media/attachment uploads with
  field-bound upload grants, and zero `'unsafe-eval'` under `'nonce-...' 'strict-dynamic'` CSP.
- **Knowledge graph:** Added additive tables (`oxshelf_page_extensions`, `oxshelf_page_ancestors`,
  `oxshelf_wikilinks`) supporting nested sub-pages up to depth 16, `[[wikilinks]]`,
  permission-filtered backlinks, optional workflow status tracking, and structured JSON frontmatter.
- **Structured block editor and document contract (`oxshelf_core::doc`):** Added a validated
  ProseMirror JSON document schema with deterministic HTML rendering, lazy-loaded inline MIT Tiptap
  block editing, CodeMirror 6 Markdown editing, strict-mode Mermaid diagrams, draft-isolated
  autosave with monotonic `draft_generation` tracking, atomic locked publish with conflict recovery,
  and round-trip compatibility with legacy Lexical, TinyMCE, and Markdown pages.

### Changed

- **Framework and template engine upgrade:** Upgraded to `laravel-rust` 0.3, `laravel-rust-http`
  0.3, `oxblade` / `oxblade-laravel` 0.6, `oxblade-basecoat` 0.3, `oxblade-icons` 0.5, `oxwire`
  0.3, and matching `0.2`/`0.3` companion crates.
- **Legacy asset retirement:** Replaced BookStack's legacy `app.js`, `styles.css`, and TinyMCE
  static bundle with the self-hosted v2 shell CSS/JS and lazy-loaded editor ES modules (0 KB editor
  JavaScript on reading pages).

### Migration from 0.1.x

- **Operators:** Run `oxshelf migrate` before starting `oxshelf serve` to apply the additive v2
  schema batches (`oxshelf_page_extensions`, `oxshelf_page_ancestors`, `oxshelf_wikilinks`,
  `oxshelf_revision_docs`, `oxshelf_draft_generations`). Existing BookStack v26.09.3 tables stay
  intact; existing MySQL/MariaDB deployments continue in place or can cut over to PostgreSQL or
  SQLite with `oxshelf migrate-db --confirm-offline-source --verify`.
- **Rust crate users:** Upgrade `laravel-rust` to `0.3`, `oxblade` / `oxblade-laravel` to `0.6`,
  and `oxwire` to `0.3`. The `0.1.x` line continues to receive security fixes until 11 March 2027.

## [0.1.1] - 2026-12-08

### Added

- **Automated BookStack v26.09.3 parity audit tooling (`conformance/bookstack/`):** Added a pinned
  343-route manifest (`routes.expected.json`), 21 static template/translation/CSS/route invariants
  (`audit-parity.py`), live crawler and BookStack oracle differential checks (`check-parity.sh`),
  and end-to-end MySQL regression tests (`parity_audit_mysql.rs`).
- **Missing BookStack web views and endpoints:** Added full styled Blade templates for `/tags`,
  `/licenses`, and `403 Forbidden`, wired `/my-account/shortcuts`, `/my-account/delete`,
  `DELETE /my-account`, `/settings/maintenance/cleanup-images`,
  `/settings/maintenance/send-test-email`, `/settings/roles/delete/{id}` user migration, and
  customization logo/icon uploads with live `/favicon.ico` serving.

### Fixed

- **BookStack UI and layout parity:** Removed duplicate page/chapter/book headings and duplicate
  book-tree sidebars, seeded all 16 BookStack default CSS color settings, populated entity excerpts,
  cover URLs, real user avatars across audit/collaboration/profile views, draft flags in the
  recycle bin, and persisted shelf view and webhook/user/role sort preferences.
- **Transactional media and upload integrity:** Made book/shelf cover uploads, admin user creation
  and edits, and self-profile updates (including language and avatar) atomic with post-commit
  cleanup and uncertain-commit ownership reconciliation; enforced pre-decode authorization checks,
  shelf-only book membership invariants, and >100 per-page listing pagination (`lists-page-count-*`
  up to 1000).
- **System image cleanup and favicon/metadata accuracy:** Captured superseded logo/icon references
  inside the settings transaction, enforced byte-exact lookup and HTML5/JSON-decoded reference
  checks across `app-custom-head` and `app-footer-links`, queued deferred or failed system-image
  cleanups for `bookstack:cleanup-images` retry, encoded custom app icons as PNG, fixed origin and
  mount-boundary matching (including percent-encoded local paths and `Cache-Control: no-cache`),
  and aligned `/manifest.json` and `/opensearch.xml` icon MIME types and sizes with served assets.

## [0.1.0] - 2026-12-08

First alpha release of OxShelf, a self-hosted knowledge base and wiki built on Laravel for Rust
targeting [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf).

### Added

- **BookStack v26.09.3 database compatibility:** Installs and recognizes the 41-table MySQL 8.0+
  and MariaDB 10.6+ schema with composite entity keys, `DB_TABLE_PREFIX`, the 103-row `migrations`
  ledger, and explicit `DB_SSL_MODE` / `DB_SSL_CA` (`MYSQL_ATTR_SSL_CA`) database TLS verification.
- **Core wiki domain, permissions, and UI:** Unified shelves, books, chapters, pages, slug history,
  permalinks, drafts, revisions, templates, recycle bin, `$2y$` bcrypt authentication, roles, users,
  settings, `JointPermissionBuilder` verified against all 35 committed PHP BookStack permission
  scenarios, and `oxblade`-compiled BookStack views with unmodified frontend bundles.
- **Editors, search, media, and collaboration:** Lexical WYSIWYG, legacy TinyMCE static bundle,
  CodeMirror 6 Markdown, draw.io, HTML/Markdown editor switching, `search_terms` full-text search
  with advanced syntax, `{{@id}}` page includes, cross-link `references`, all four image storage
  modes (including `local_secure_restricted` and S3), private attachments with MIME sniffing and
  `Range` streaming, nested comments with `@mentions`, tags, favourites, and book sort rules.
- **REST API, audit log, webhooks, and notifications:** BookStack-compatible `/api/*` content,
  collaboration, search, tag, export, import, and administration routes with session-over-token
  precedence, `ListingResponseBuilder`, `/api/docs`, bcrypt-hashed API tokens, `activities` audit
  logging with `IP_ADDRESS_PRECISION` masking, DNS-pinned SSRF-safe webhooks, entity watches, and
  queued SMTP/Sendmail notifications.
- **Exports, portable imports, visual diffs, locales, and themes:** HTML, Markdown, plaintext,
  pure-Rust PDF (plus direct-argv `EXPORT_PDF_COMMAND` / `WKHTMLTOPDF`), and portable ZIP exports;
  hardened portable ZIP import; visual revision HTML diffs; all 53 BookStack locales with
  `Accept-Language` negotiation; Visual Theme System overrides, modules, `ViewBlock` home layouts,
  and `oxshelf theme-migrate --preflight`.
- **MFA and enterprise SSO:** TOTP and backup-code MFA with role enforcement and one-way legacy
  BookStack `mfa_values` decryption/upgrade (without PHP `unserialize`), OIDC, all 10 Socialite
  OAuth drivers, LDAPv3 over mandatory StartTLS/LDAPS, SAML 2.0 (SP/IdP-initiated SSO, metadata
  autoload, SLO, and strict XML signature verification), and `GroupSyncService` role mapping.
- **Built-in OAuth 2.1 MCP server:** Streamable HTTP `/mcp` server with RFC 9728/8414 mount-aware
  discovery, DCR and CIMD registration, PKCE S256, dedicated `access-mcp` permission, least-privilege
  `mcp:read` / `mcp:write` / `mcp:delete` scopes, optimistic `expected_revision_count` conflict
  checks, and server-derived revision and activity client attribution.
- **Maintenance CLI, upgrade tooling, single-binary packaging, and OpenTelemetry:** All 16
  `bookstack:*` commands, `oxshelf:migrate-from-bookstack` (`--dry-run` / `--apply` /
  `--rebuild-indexes`), `/status`, `/robots.txt`, `/manifest.json`, `/opensearch.xml`, `/licenses`,
  embedded single-binary runtime assets with `OXSHELF_DATA_DIR`, `--version` and `--healthcheck`,
  multi-architecture OCI `Dockerfile`, built-in pure-Rust OTLP/HTTP trace export with graceful
  shutdown, 11 parser fuzz targets with CI corpus replay, and complete operator documentation.
