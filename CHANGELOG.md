# Changelog

All notable changes to this package. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow the package standards'
versioning rules: while the version is `0.x`, a minor release may break, a patch never does.

## [Unreleased]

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
