# Threat model

This document describes the security boundaries, threats, and mitigations for `oxshelf` (`security_sensitive = true`), a self-hosted knowledge base and wiki built on Laravel for Rust porting BookStack. Because OxShelf stores private organizational knowledge, accepts untrusted rich-text/Markdown uploads, executes authentication and SSO flows, serves public and private attachments, and exposes REST and MCP endpoints, security invariants must hold from M0 onward.

## 1. Assets and security goals

- **Wiki content confidentiality and authorization:** Shelves, books, chapters, pages, attachments, images, revisions, search terms, and MCP results must enforce BookStack's `joint_permissions` model identically across web routes, search, exports, REST API, and MCP tools.
- **Credentials and secrets:** User password hashes (`$2y$` bcrypt), API token secrets, MFA TOTP secrets and backup codes (`mfa_values`), session identifiers, mail credentials (`MAIL_PASSWORD`), and `APP_KEY` must never leak into logs, error messages, `Debug` output, search indexes, or HTML responses.
- **Database integrity and one-way migration safety:** Schema migrations and prefixed queries (`DB_TABLE_PREFIX`) must prevent SQL injection, preserve `users.external_auth_id` binary collation (`utf8mb4_bin`), and fail safely without corrupting an existing BookStack MySQL/MariaDB database.
- **Browser and host integrity:** Rendered HTML/templates, uploaded media, file-backed cache/sessions, and PDF/ZIP exports must prevent stored XSS, path traversal, SSRF, and decompression or nesting DoS.

## 2. Trust boundaries and entry points

1. **HTTP web, REST API, and MCP requests** (untrusted user input: URLs, query parameters, cookies, bearer tokens, HTML/Markdown bodies, uploaded files, webhook definitions, and subpath-mounted `APP_URL` prefixes).
2. **Database boundary (`oxshelf-core`):** Parameterized `sqlx` queries against MySQL/MariaDB tables with optional `DB_TABLE_PREFIX`. Table prefix configuration comes strictly from trusted environment configuration, validated to an explicit ASCII identifier allowlist before SQL interpolation.
3. **Filesystem boundary (`oxshelf-cache`, `oxshelf-lang`, future media/theme loaders):** Cache files, session files, translation catalogs, and theme overrides must remain strictly confined to their configured root directories.
4. **Outbound network boundary (`oxshelf-mail`, future webhooks/SSO/exports):** SMTP connections must use TLS (`rustls`), never log credentials, and validate header/recipient inputs against CRLF injection.

## 3. Threats and mitigations

### T1. SQL injection via dynamic table prefix or composite-PK queries

- **Risk:** `DB_TABLE_PREFIX` must be interpolated into table names because SQL bind parameters cannot bind identifiers. An unvalidated prefix or ad-hoc string concatenation in queries would allow SQL injection.
- **Mitigation:**
  - Validate `DB_TABLE_PREFIX` strictly against `^[A-Za-z0-9_]*$` (with bounded length) at config load time; reject any other character before any query runs.
  - Use bound `sqlx` parameters for every data value, including composite primary keys `(id, type)` and `(role_id, entity_type, entity_id)`.

### T2. Path traversal and symlink escape in file cache, file sessions, and translation overlays

- **Risk:** Untrusted cache keys, session IDs, locale codes (`../../etc/passwd`), or theme names could escape `storage/framework/cache`, `storage/framework/sessions`, or `lang/` directories, allowing arbitrary file read, overwrite, or deletion.
- **Mitigation:**
  - `oxshelf-cache` hashes cache keys before mapping to disk paths, validates session IDs strictly to safe ASCII alphanumeric/hex characters, refuses symlinks at final cache/session paths (`symlink_metadata`), and writes atomically via temp file + rename within the target directory.
  - `oxshelf-lang` validates locale identifiers and group names against strict safe-character allowlists (`[A-Za-z0-9_-]`), never allowing path separators or `..` segments when resolving base or theme-override catalogs.
  - **Directory trust assumption:** Storage, cache, session, and theme directories (and their ancestor paths) must be owned and writable exclusively by the OxShelf application principal. Pre-existing symlinks placed in ancestor directories by another local user are outside the application boundary.

### T3. Secret leakage in configuration, logs, and errors

- **Risk:** `OxShelfConfig` or `oxshelf-mail` structs implementing derived `Debug` (or returning `sqlx::mysql::MySqlConnectOptions`) could print `DB_PASSWORD`, `MAIL_PASSWORD`, or `APP_KEY` into panic output, logs, or tracing spans.
- **Mitigation:**
  - Redact sensitive fields in custom `Debug` implementations across `OxShelfConfig` and `oxshelf-mail`, and keep raw `MySqlConnectOptions` crate-private behind pool/connection constructors.
  - Typed error enums carry structured failure reasons without echoing passwords, raw tokens, or connection credentials.

### T4. Email header injection and unencrypted transport (`oxshelf-mail`)

- **Risk:** Newlines (`\r`/`\n`) in sender names, subjects, or addresses could inject arbitrary SMTP headers. Misconfigured TLS could silently downgrade credentials or message contents to cleartext over non-loopback networks.
- **Mitigation:**
  - Construct messages through an internal `EmailMessage` value type backed by `lettre`'s typed address/header APIs (rejecting CRLF header injection).
  - Require TLS (`tls`/`smtps` or `starttls`) for all non-loopback SMTP hosts by default (both authenticated and unauthenticated); plaintext `none` is permitted only for loopback hosts (`localhost`, `127.0.0.1`, `::1`) unless an explicit insecure-plaintext opt-in is configured.
  - Use `rustls` exclusively (no native OpenSSL dependency).

### T5. Authorization bypass and stored XSS (M1–M6 forward invariants)

- **Risk:** Missing `joint_permissions` joins, permissive HTML sanitization, or subpath `APP_URL` redirect bugs can expose restricted wiki pages or execute script in users' browsers.
- **Mitigation:**
  - Centralize entity visibility checks in `oxshelf-core` so every web, search, API, export, and MCP query passes through the same `joint_permissions` filter.
  - Sanitize all untrusted rich HTML via `laravel-rust-purifier` (`GIN-3153`) and validate `APP_URL` subpath normalization strictly to prevent open redirects or prefix-bypass routing.
  - Maintain `#![forbid(unsafe_code)]`, `clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`, and `cargo-deny` across all workspace crates.

## 4. Residual risks and non-goals (M0 scope)

- M0 implements the schema baseline, repositories, configuration, translation/cache/mail adapters, and health/status endpoint only; full authentication, RBAC enforcement, HTML sanitization, SSO, and MCP authorization land in M1–M6 and will expand this threat model with concrete route-level invariants and fuzz targets for each parser added.
- Operators remain responsible for TLS termination at the reverse proxy, database transport encryption, strong `APP_KEY` generation, and filesystem permissions on the host.
