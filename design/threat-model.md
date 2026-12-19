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
5. **Identity provider boundary (M5):** OIDC providers, SAML2 IdPs, LDAP directories and the 10 Socialite providers are operator-configured, but everything they return is untrusted until verified: ID tokens, userinfo, SAML responses and metadata, LDAP entries and thumbnails, provider profiles and group claims. The browser carries authorization responses and SAML POSTs, so state, nonce, PKCE, `InResponseTo` and the ACS handoff ID bind them to the initiating session.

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
  - Require TLS (`tls`/`smtps` or `starttls`) for all non-loopback SMTP hosts (both authenticated and unauthenticated); plaintext `none` is permitted only for unauthenticated loopback relays (`localhost`, `127.0.0.1`, `::1`).
  - Use `rustls` exclusively (no native OpenSSL dependency).

### T5. Authorization bypass, privilege escalation, and draft/visibility leaks (M1)

- **Risk:** Missing `joint_permissions` joins, stale rows after role removal, mismatched direct vs SQL authorization, missing source `Delete` checks on moves, hidden parent-book slug leaks on `/link/{id}`, or non-admin `UsersManage` users inviting/altering administrators can expose private wiki content or escalate privileges.
- **Mitigation:**
  - `JointPermissionBuilder` and `PermissionApplicator` centralize all entity visibility checks (`entities`, `entity_container_data`, `entity_page_data`, `slug_history`, `page_revisions`, `/link/{id}`, profiles, and recycle bin) using strict `ONLY_FULL_GROUP_BY` `MAX(status)` / `MAX(owner_id)` aggregation.
  - Accounts with zero roles fail closed across both direct checks and SQL queries. Entity-scoped rebuilds delete existing rows for affected composite keys `(entity_type, entity_id)` inside the transaction before reinserting.
  - All 35 scenarios of BookStack's `tests/Permissions/Scenarios/` match 100% between pinned BookStack `v26.09.3` PHP and OxShelf Rust across `func_view`, `query_view`, and all 189 materialized `joint_permissions` rows.
  - Page/chapter moves require source `View`, `Update`, and `Delete` plus destination `Create`; shelf permission copying requires shelf `View` and `RestrictionsManage`; container default-template assignment checks actor visibility; numeric AJAX routes resolve visible scope first (returning `404` for hidden or other-user drafts); public/guest actors are unconditionally excluded from drafts even if `owned_by` matches the public user ID; `/link/{id}` requires parent book visibility.
  - Non-admin user managers cannot invite, edit, or delete administrators and cannot strip roles without `UserRolesManage`. Deleting the `admin`/`public` system roles, the sole admin, or an active registration role is blocked inside the write transaction.

### T6. Credential theft, collation email hijack, session fixation, and stale sessions (M1)

- **Risk:** Collation-equivalent `utf8mb4_unicode_ci` email lookups could deliver password-reset tokens to attacker-controlled mailboxes; compromised sessions could survive password recovery or MFA-enforcement changes; unthrottled auth endpoints invite online brute-forcing or account enumeration via SMTP latency; pending invites could remain redeemable after a password is set.
- **Mitigation:**
  - Passwords use `$2y$` bcrypt (min 8 characters, max 71 bytes for new hashes, 72 bytes for legacy verification, configurable cost defaulting to 12 for both real and dummy timing hashes), rejecting `'!'`/empty hashes and system `public` logins.
  - `create_password_reset` returns the stored canonical `users.email` inside the issuance transaction, and both SMTP delivery and reset URLs use strictly that stored address. Reset delivery runs asynchronously on a bounded task without logging tokens; public auth endpoints enforce bounded sliding-window throttling (`429` before bcrypt).
  - Sessions rotate ID and CSRF token on login, logout, registration, password reset, invite redemption, and password change, and bind to a password-derived authentication fingerprint so any password change immediately invalidates all other active sessions. Session restoration rechecks account existence, MFA enforcement, and email-confirmation policy.
  - Password reset, email confirmation, and invite tokens use `subtle::ConstantTimeEq`, expiry checks, and transactional single-use consumption; setting a password invalidates outstanding invites and password-reset rows in the same transaction.

### T7. CSRF, `_method` spoofing, open redirects, CSP bypass, and form/session DoS (M1)

- **Risk:** Cross-site form posts, `GET` state mutations, unvalidated `intended`/`_return` redirect parameters, missing CSP nonces, oversized form field allocations, or unbounded anonymous session-file creation can hijack user actions or exhaust server resources.
- **Mitigation:**
  - Every state-changing HTTP request (`POST`, `PUT`, `PATCH`, `DELETE`) enforces bounded body and form parsing (4 MiB body cap, field-count/key/value caps) and constant-time `subtle` CSRF token verification **before** applying `_method` form overrides (`PUT`/`PATCH`/`DELETE` on `POST` only). `GET /create-page` is strictly read-only; draft creation and publishing require CSRF-protected `POST`.
  - Cookies set `HttpOnly`, `SameSite=Lax`, mount-scoped `Path`, and `Secure` on HTTPS (`SESSION_SECURE_COOKIE=true`). Flashed `old_input` strips `password`, `password_confirmation`, and `current_password` case-insensitively and enforces byte budgets. Static/status routes bypass session creation; expired sessions are reaped via throttled periodic GC.
  - `url()`, `entity_url()`, `intended`, and `_return` strictly enforce origin and mount confinement (rejecting external origins, `//`, `\`, control chars, and dot segments). Dynamic responses emit per-request CSPRNG CSP nonces (`script-src 'nonce-...' 'strict-dynamic' 'self'`), `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`, `Referrer-Policy: same-origin`, and `Cache-Control: private, no-store`.

### T8. Stored XSS and view/asset/icon path traversal (M1)

- **Risk:** Untrusted wiki HTML/Markdown or migrated legacy content can inject scripts; malicious asset, icon, or theme view paths could traverse outside configured directories or follow symlinks.
- **Mitigation:**
  - Non-empty Markdown renders via `comrak` before HTML purification; page HTML, revisions, autosaves, and container `description_html` pass through published `laravel-rust-purifier` on write and display projection (forbidding scripts, event attributes, SVG/MathML, iframes, forms, and `javascript:`/`data:` URIs).
  - `oxshelf-views` uses descriptor-relative `O_NOFOLLOW` confined file opens on Unix for static public assets (`public/dist/` and root images), SVG icons (via `oxblade-icons`), and migrated `.blade.html` templates (for both `compile_all()` and runtime `render()`), with explicit `oxblade` depth, output, iteration, expansion, and work budgets. Non-Unix platforms rely on the documented read-only application-owned deployment tree.
  - Maintain `#![forbid(unsafe_code)]`, `clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`, and `cargo-deny` across all workspace crates.

### T9. Unauthorized media/attachment access, path traversal, and active-content upload XSS (M2)

- **Risk:** Uploaded images, draw.io diagrams, or attachments could escape `uploads/` via crafted filenames or symlinks; in `local_secure_restricted` mode, guessing an image path could expose private wiki diagrams/screenshots; uploading disguised HTML/SVG files as images or attachments could execute stored XSS when served inline; malformed HTTP `Range` headers or multi-gigabyte uploads could exhaust memory or disk.
- **Mitigation:**
  - All local image and attachment paths pass through strict path normalization and Unix `O_NOFOLLOW` descriptor-relative confinement under configured `public/uploads/` or `storage/uploads/` roots; filenames are sanitized/generated server-side and never trusted for directory traversal.
  - `local_secure` requires an authenticated session (`app-public` guest rules honored consistently); `local_secure_restricted` resolves the `images` record by path and enforces `PermissionApplicator` `View` permission on the owning page/entity, returning `404` when unauthorized.
  - `AttachmentService` enforces `PermissionApplicator` visibility on the owning page for `GET /attachments/{id}` and rejects unsafe external link schemes (`javascript:`, `vbscript:`, `data:`, `file:`).
  - `WebSafeMimeSniffer` sniffs magic bytes against BookStack's explicit safe-MIME allowlist: HTML, SVG, XML, and unknown binary types are downgraded to `text/plain` or `application/octet-stream`, served with `X-Content-Type-Options: nosniff` and `Content-Disposition: attachment` by default (`?open=true` only renders safe allowlisted types inline). Image uploads are decoded/validated via `laravel-rust-image` within bounded pixel dimensions and `FILE_UPLOAD_SIZE_LIMIT`.
  - HTTP `Range` parsing enforces single-range bounds validation (`416 Range Not Satisfiable` on invalid/unsatisfiable ranges) and streams slices without loading arbitrarily large files into memory.

### T10. Transclusion IDOR, cycle DoS, and stored XSS in `PageIncludeParser`, comments, and Markdown (M2)

- **Risk:** Crafted `{{@pageId}}` or `{{@pageId#section}}` include tags could exfiltrate restricted pages or cause exponential expansion via recursive cycles (`A -> B -> A`); comment HTML or `@mention` payloads could inject scripts or leak private user accounts; Markdown or WYSIWYG-to-Markdown conversion could bypass HTML sanitization.
- **Mitigation:**
  - `PageIncludeParser` checks `PermissionApplicator` `View` permission for every referenced target page (never including drafts or unauthorized pages) and tracks `(visited_page_ids, depth <= 5)` plus output-size bounds to stop cycles and amplification bombs.
  - Comments sanitize submitted HTML through `laravel-rust-purifier`, enforce page visibility and `comment-*` role permissions on create/update/archive/delete, and scope `/search/users/mention` to permitted actors without exposing user emails or private metadata.
  - Markdown rendering uses published `laravel-rust-markdown` followed by `laravel-rust-purifier` HTML sanitization on write and display; HTML-to-Markdown uses published `laravel-rust-html-to-markdown` with bounded depth (`max_depth`) and escaped attributes in BookStack's custom converters.

### T11. Search index / query parser SQL injection, permission leakage, and query DoS (M2)

- **Risk:** User-supplied search strings (`"exact"`, `[tag=val]`, `{filter:val}`) could inject SQL, reveal restricted entities via search suggestions/tag autocomplete/references, or cause expensive unbounded joins.
- **Mitigation:**
  - Every `SearchRunner`, `/search/suggest`, `/search/entity-selector`, `/ajax/tags/suggest/*`, `/templates`, and `/*/references` query uses bound `sqlx` parameters exclusively (escaping `LIKE` wildcards where literal matching is intended), enforces `SearchOptions` term/filter count caps, and passes through `PermissionApplicator::restrict_entity_query` (excluding drafts of other users and guests).

### T12. Unauthorized book re-parenting and cross-entity privilege escalation in sorting & AJAX routes (M2)

- **Risk:** `PUT /books/{bookSlug}/sort` accepts a client-supplied hierarchy map that could attempt to move chapters or pages from books the caller cannot delete/edit into a book they control, or leave stale `joint_permissions`.
- **Mitigation:**
  - `BookSorter` validates `View` + `Update` on every moved item (plus source `Delete` and destination `Create` when `book_id` changes), rejects unknown/unauthorized IDs atomically inside the transaction, and triggers `JointPermissionBuilder::rebuild_for_entity` for affected books/chapters/pages.

### T13. REST API token theft, auth precedence bypass, cookie-CSRF, and listing SQL injection (M3)

- **Risk:** Accepting state-changing requests over session cookies on `/api/*` would allow cross-site CSRF against API endpoints; ignoring cookie precedence or allowing expired/unconfirmed tokens could bypass access controls; user-supplied `sort` or `filter[col:op]` parameters in `ListingResponseBuilder` could inject SQL or expose restricted rows; non-admin `UsersManage` accounts creating API tokens for administrators could escalate privileges; unthrottled API endpoints invite brute-force or resource exhaustion.
- **Mitigation:**
  - `/api/*` enforces BookStack's exact `StartSessionIfCookieExists` + `ApiAuthenticate` precedence: when the session cookie is present, session auth takes precedence, requires `Permission::AccessApi` + app access, and strictly rejects every non-`GET` method with `403`.
  - Token authentication (`ApiTokenGuard`) parses `Authorization: Token <token_id>:<secret>`, verifies bcrypt hashes against `api_tokens.secret`, checks `expires_at > now`, enforces `Permission::AccessApi`, and rejects users awaiting email confirmation. Raw token secrets are flashed once on web creation and never stored in plaintext, logged, or returned in listings.
  - Non-admin `UsersManage` actors are forbidden from creating, editing, viewing, or deleting API tokens belonging to administrators or the `public` system user; all token lookups bind `(id, user_id)`.
  - `ListingResponseBuilder` validates every `sort` column, `filter` column, and operator against explicit static allowlists per endpoint, binds all filter values as SQL parameters, clamps `count` to `1..=API_MAX_ITEM_COUNT`, and composes strictly over `PermissionApplicator`-restricted queries.
  - Per-user sliding-window rate limiting (`API_REQUESTS_PER_MIN`, default 180) returns `429` with standard rate-limit headers; all `/api/*` errors return BookStack's bounded `{error: {code, message, validation?}}` JSON envelope without stack traces or internal secrets.

### T14. Webhook SSRF, DNS rebinding, redirect leaks, and outbound queue exhaustion (M3)

- **Risk:** An administrator-configured webhook URL (or a malicious `301`/`302`/`307`/`308` redirect target, or a DNS record rebinding between validation and TCP connect) could reach loopback services, link-local cloud metadata endpoints (`169.254.169.254`, `fe80::/10`), private RFC 1918 / ULA networks, or IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`). Slow or unbounded webhook responses could tie up worker tasks.
- **Mitigation:**
  - `SsrUrlValidator` requires `http`/`https`, rejects percent-encoded slashes in hostnames and credential-stripping tricks, matches BookStack's `ALLOWED_SSR_HOSTS`, resolves DNS once, rejects loopback, private, link-local, unspecified, multicast, CGNAT (`100.64.0.0/10`), benchmark, documentation, and IPv4-mapped/compatible IPv6 non-global addresses unless explicitly allowed by operator policy (`OXSHELF_ALLOW_INTERNAL_SSR=true` or an explicit non-wildcard host/IP allowlist entry), and pins the validated socket addresses on the HTTP client (`resolve_to_addrs`) to eliminate TOCTOU DNS rebinding.
  - Redirects are handled manually up to a strict hop cap (`<= 5`), preserving POST method/body on strict redirects and re-running `SsrUrlValidator` + DNS pinning on every hop before connecting.
  - Webhook delivery runs asynchronously through the DB-backed `jobs`/`failed_jobs` queue with bounded concurrency, bounded per-request timeout (`1..=600s`, connect timeout `10s`), and bounded response-body reads; failed deliveries record truncated error summaries in `webhooks.last_error` without leaking internal credentials.

### T15. Notification permission leakage, mail command injection, and audit-log IP exposure (M3)

- **Risk:** Watch or `@mention` notifications could leak page titles, comment bodies, or restricted parent book/chapter names to users who lost access or lack `ReceiveNotifications`; executing `MAIL_SENDMAIL_COMMAND` through a shell could allow command injection; storing raw client IPs when `IP_ADDRESS_PRECISION < 4` would violate operator privacy configuration.
- **Mitigation:**
  - Every notification handler re-evaluates recipient eligibility (`recipient.id != initiator.id`, `Permission::ReceiveNotifications`, `PermissionApplicator::check_ownable_user_access(..., View)` on the target page and separately on each parent book/chapter before emitting path lines, and `ignore = 0` watch overrides) before enqueueing or sending mail.
  - `oxshelf-mail` `SendmailTransport` splits `MAIL_SENDMAIL_COMMAND` into executable + literal arguments (rejecting empty/NUL/shell metacharacters) and spawns the process directly via `tokio::process::Command` (never `sh -c`), piping RFC 5322 bytes over stdin without logging addresses or message content.
  - `IpFormatter` applies `IP_ADDRESS_PRECISION` (`0..=4`) to both IPv4 and IPv6 addresses before inserting into `activities.ip`; `GET /settings/audit` and `GET /api/audit-log` both require `settings-manage` and `users-manage`.

### T16. PDF export SSRF, local-file disclosure, and external command injection (M4)

- **Risk:** Crafted page HTML (`<img>`, CSS `url(...)`, `<link>`, `<iframe>`) rendered into HTML or PDF could attempt to read local server files (`file:///etc/passwd`, `/uploads/images/...` belonging to unauthorized pages under `local_secure_restricted`), trigger outbound requests to internal metadata/loopback hosts, or exploit shell interpolation or unresolved asset URLs in `EXPORT_PDF_COMMAND` / `WKHTMLTOPDF`.
- **Mitigation:**
  - Contained HTML and `laravel-rust-pdf` exports evaluate every BookStack upload URL through `ImageService` / `AttachmentService` with the requesting actor's `UserContext`, enforcing `local_secure_restricted` authorization before embedding or returning bytes.
  - Before synchronous `laravel-rust-pdf` rendering, a bounded async resource-preparation pass loads confined `public/` assets (`O_NOFOLLOW`, rejecting `file://` escapes and symlinks), authorizes BookStack uploads, and blocks all remote HTTP(S) fetches unless `ALLOW_UNTRUSTED_SERVER_FETCHING=true` (validating every URL and redirect hop through DNS-pinned `SsrUrlValidator` with timeouts and byte caps); `laravel-rust-pdf`'s synchronous `ResourceResolver` serves only those pre-approved bytes.
  - `ExportFormatter` converts `<iframe>` tags to safe links (rejecting active schemes) and uses script-stripped `CustomHtmlHeadContentProvider::for_export()`; contained HTML exports emit a restrictive `Content-Security-Policy` meta tag.
  - `EXPORT_PDF_COMMAND` and `WKHTMLTOPDF` (`WKHTMLTOPDF` enabled only when `ALLOW_UNTRUSTED_SERVER_FETCHING=true`) are split into executable + literal argv (rejecting NUL and shell metacharacters) and spawned directly via `tokio::process::Command` without `sh -c`, operating on files inside a `0700` per-invocation temporary directory with strict timeouts and cleanup on every path. When `ALLOW_UNTRUSTED_SERVER_FETCHING=false`, OxShelf inlines approved local assets (including stylesheet `@import`/`url(...)` dependencies) and strips all remaining unresolved `http(s)://`, `//`, `file://`, and uninlined `<link>` asset references before passing `{input_html_path}` to `EXPORT_PDF_COMMAND`.

### T17. ZIP import bombs, path traversal, privilege escalation, and malicious payloads (M4)

- **Risk:** Uploaded ZIP import archives can forge central-directory uncompressed sizes (ZIP bombs), embed `../` or symlink entry names (Zip Slip), smuggle executable/script/polyglot files as images or HTML, reference another user's pending import ID, or create books/chapters/pages/media outside the actor's granted permissions.
- **Mitigation:**
  - Pending imports are stored under confined `storage/uploads/files/imports/` (outside `public/`); every `imports` query/mutation requires `Permission::ContentImport` and restricts access to `created_by = actor.id` unless the actor has `Permission::SettingsManage`.
  - `ZipExportReader` rejects symlinks, absolute paths, `..`, backslashes, NUL bytes, and excessive entry counts; `ZipExportValidator` counts cumulative file sizes across every reference use against `5 * FILE_UPLOAD_SIZE_LIMIT`, and streaming extraction enforces actual decompressed byte limits via bounded `Read::take` (`data.json <= FILE_UPLOAD_SIZE_LIMIT`, each member `<= FILE_UPLOAD_SIZE_LIMIT`, cumulative extracted bytes `<= 5 * FILE_UPLOAD_SIZE_LIMIT`).
  - Imported images are decoded/validated through `laravel-rust-image`, uploaded attachments are sniffed via `WebSafeMimeSniffer`, external links reject active schemes, and page/container HTML passes through `laravel-rust-purifier`.
  - `ZipImportRunner` re-validates archives on run, validates parent entity visibility and type, checks BookStack's exact book/chapter/page/image/attachment creation permission matrix before writing, runs entity writes inside a transaction, and deletes newly persisted storage files if the transaction rolls back.

### T18. Visual theme traversal, arbitrary PHP execution, CSP bypass, and revision-diff XSS/DoS (M4)

- **Risk:** Malicious `APP_THEME` values, symlinks inside `themes/`, or crafted `/theme/{theme}/{path}` requests could read files outside the active theme directory; executing PHP `functions.php` would violate OxShelf's non-PHP runtime boundary; custom head HTML could break CSP or inject scripts into exports; untrusted HTML revision diffs could trigger script execution or quadratic diff stalls.
- **Mitigation:**
  - `APP_THEME` is restricted to safe single path segments (`[A-Za-z0-9_-]+`); all theme views, icons, language catalogs, module manifests, and public assets use descriptor-relative `O_NOFOLLOW` confinement on Unix and symlink rejection on all platforms.
  - `GET /theme/{theme}/{path}` serves files only when `{theme}` matches the active `APP_THEME`, normalizes `{path}` strictly inside `public/`, uses a dedicated theme-asset MIME resolver (recognizing CSS/JS/SVG/fonts/images without allowing arbitrary HTML execution), and emits `X-Content-Type-Options: nosniff`.
  - OxShelf never evaluates PHP `functions.php`; `oxshelf theme-migrate --preflight` performs strictly read-only static inspection and reports PHP-only constructs.
  - `CustomHtmlHeadContentProvider::for_web()` injects the per-request CSP nonce onto both `<script>` and `<style>` elements while `for_export()` excludes module head fragments and strips `<script>` and active content.
  - Revision diffs run through bounded `laravel-rust-htmldiff` (`Limits` input/token/work-budget caps) and pass the resulting diff HTML through `laravel-rust-purifier` before rendering.

### T19. MFA bypass, brute force, replay, and legacy `mfa_values` deserialization (M5)

- **Risk:**
  - Six-digit TOTP codes and backup codes can be brute-forced online.
  - A TOTP code seen by an attacker (shoulder-surfing, a phishing relay) stays valid for its ±1 step window. BookStack calls `verifyKey` with no last-used step, so the code can be replayed.
  - Two concurrent requests can spend the same backup code.
  - A pending partial login (`auth-login-last-attempted`) planted in a fixated session lets the attacker finish **MFA setup** for a victim whose role enforces MFA, because `AuthenticatedOrPendingMfa` admits pending-setup users. The attacker then enrolls their own TOTP.
  - Legacy `mfa_values` rows are Laravel `encrypt()` output wrapping PHP-serialized data. Feeding decrypted bytes to a general PHP-unserialize implementation would invite object injection, reference and recursion bombs, and memory exhaustion.
  - A non-admin `users-manage` actor can reset an administrator's MFA (`UserController::resetMfa` checks only `users-manage`).
  - An MFA secret or code could leak through logs, `Debug`, flash messages or the session cookie.
- **Mitigation:**
  - **Legacy parser:** the Laravel envelope's `mac` is verified in constant time before AES-256-CBC decryption. The plaintext is accepted **only** as the exact grammar `s:<decimal byte length>:"<exactly that many bytes>";` with no trailing data, bounded to 8 KiB. Every other PHP type tag (`O:`, `C:`, `a:`, `r:`, `R:`, `i:`, `b:`, `d:`, `N;`) is a typed error, and nothing is ever instantiated. The inner value is then validated per method: Base32 TOTP secrets of 16 to 128 characters, or a JSON array of at most 16 `[a-z0-9]{5}-[a-z0-9]{5}` strings. Fuzz targets cover the envelope and the parser.
  - **Forward-only envelope:** rewritten rows use AES-256-GCM under an HKDF-SHA256 subkey of `APP_KEY`, with associated data `"<user_id>:<method>"`, so ciphertext can't be swapped between users or methods. Legacy ciphertext is never written back.
  - **Verification:** TOTP and backup codes are compared in constant time. TOTP verification and replay-counter updates run directly against the `FOR UPDATE`-locked `mfa_values` row inside one transaction, accepting only a time step **greater** than the stored `last_step` with a compare-and-swap on the row. Backup codes remove **every** matching copy (closing legacy duplicate-code replay) in the same transaction and compare-and-swap that accepted them, deduplicating v1 writes. Each code works once, even concurrently.
  - **Throttling:** `MfaVerificationLimiter` increments before checking: 5 failures per user and 60 per IP per minute, keyed `mfa-attempt::user::<id>` and `mfa-attempt::request::<ip>` with the IP resolved through trusted proxies. On lockout it **clears the partial login** and returns `429`, so the attacker has to pass the first factor again.
  - **Partial login:** the pending state expires after 3600 s and is bound to the user ID and the credential fingerprint. All MFA `POST` and `DELETE` routes need the M1 CSRF token. The session ID and CSRF token rotate when a partial login **starts** and again on completion. `reattempt_login_for` refuses a user that isn't the pending one. `/mfa/setup` admits a pending user only when MFA is required and **no** method is enrolled, so an attacker can't add a method to skip verification.
  - **Session restore:** restore re-evaluates `mfa_enforced` and requires the verified marker. Removing a method, an admin reset or a password change voids existing verification.
  - **Admin reset:** it applies M1's guard that non-admins can't modify administrators, invalidates the target's other sessions, and synchronizes with session rotation so an in-flight rotating request cannot persist a successor after its predecessor was invalidated.
  - **Secret handling:** setup secrets live only in the server-side session, never in cookies or URLs (the QR is an inline SVG). They are never logged, flashed or included in `Debug`. A missing `APP_KEY` stops MFA instead of falling back to plaintext.

### T20. OIDC token forgery, algorithm confusion, SSRF, state/nonce/PKCE replay, and claim spoofing (M5)

- **Risk:**
  - A forged or substituted ID token signs an attacker in: `alg: none`, HS256 using the IdP's RSA public PEM as the HMAC secret, or a token for another client or issuer.
  - Login CSRF or code injection binds a victim's browser to the attacker's account.
  - A replayed authorization response or code is reused.
  - Discovery points the server's JWKS, token or userinfo fetches at internal or cleartext endpoints.
  - An IdP-supplied `picture` claim drives server-side requests to internal hosts. BookStack's `UserAvatars::getAvatarImageData` has no SSRF check.
  - `sub`, `iss`, `aud` or `azp` are spoofed or ambiguous.
  - The debug dump exposes tokens.
- **Mitigation:**
  - **Algorithms:** the default allowlist is `RS256` only (BookStack parity). `OIDC_ALLOWED_ALGS` may add only RSA-PKCS1, RSA-PSS or ECDSA algorithms. `none` and `HS*` are config errors. The token's `alg` must match the selected JWK's `kty` and declared `alg`, and `kid` picks the key when present. Keys come only from operator config (a `file://` PEM) or from discovered JWKS filtered to `use=sig`. A key embedded in the token header (`jwk`, `x5u`, `jku`) is never trusted.
  - **Claims:** `iss` must equal `OIDC_ISSUER` exactly, and discovery's `issuer` must match too. `aud` must contain the client ID and have exactly one entry. `azp`, when present, must equal the client ID. `exp + 120 s > now`, and `iat` must be within `[now - 1 day, now + 120 s]`. `sub` must be non-empty, and the userinfo `sub` must equal the ID token's.
  - **Account identity:** accounts bind **only** to `external_auth_id` (from `OIDC_EXTERNAL_ID_CLAIM`, default `sub`) using exact-byte matching (`utf8mb4_bin` + `OCTET_LENGTH` + byte check, never crossing trailing spaces), failing closed on blank IDs or legacy duplicates, serialized under `lock_domain` + `FOR UPDATE`, and never auto-linking by email. An email collision with another account fails the login.
  - **Flow binding:** `state` is single use, compared exactly, and valid for 180 s. PKCE S256 keeps its verifier only in the server-side session. **OxShelf adds a nonce**, which must match the ID token's. An already signed-in session can't complete an OIDC callback.
  - **Server-side fetches:** discovery, JWKS, token and userinfo require `https://` (including `jwks_uri`, which BookStack doesn't check). They follow no redirects, time out after 5 s, accept only JSON or `application/jwt` bodies, and stop at 64 KiB (256 KiB for JWKS). Discovery results are cached for 15 minutes per issuer.
  - **Avatars:** the `picture` claim is untrusted per-user data. It is fetched only with `OIDC_FETCH_AVATAR`, through M3's DNS-pinned `SsrUrlValidator` with per-hop checks, then MIME-sniffed and decoded under `laravel-rust-image` limits.
  - **Debug dump:** `OIDC_DUMP_USER_DETAILS` runs only after signature, `iss` and `aud` validation (BookStack dumps before validating), contains claims only, and is sent `no-store`.
  - **Logout:** the end-session URL comes only from config or discovery. `post_logout_redirect_uri` is OxShelf's absolute logout URL.

### T21. SAML2 XXE, signature wrapping, C14N divergence, replay, condition bypass, and ACS handoff tampering (M5)

- **Risk:**
  - SAML responses are attacker-supplied XML that reaches an unauthenticated endpoint. Possible attacks:
    - External entities or DTD expansion (XXE, billion laughs).
    - XML Signature Wrapping (XSW 1–8), which moves the signed assertion while the application consumes an unsigned one.
    - Comment or canonicalization tricks that change the NameID after signing.
    - Replaying a captured assertion.
    - Ignoring `InResponseTo`, `Destination`, `Recipient`, `Audience`, `NotBefore` or `NotOnOrAfter`.
    - Trusting a `KeyInfo`-embedded certificate.
    - Downgrading to SHA-1.
  - The POST→GET ACS handoff stores the response server-side. A guessable or reusable handoff ID, or a cache entry readable by other code, could let an attacker inject or replay a response into another browser's session.
  - `SAML2_ONELOGIN_OVERRIDES` could switch off strict mode.
- **Mitigation:**
  - **Parsing:** the parser rejects DTDs and doesn't resolve entities. It caps nesting depth, size, node count and attributes.
  - **Signatures:**
    - There must be exactly one assertion.
    - The signature reference must be a same-document `#ID` that resolves to **the element whose data is consumed**, either the assertion or the response that encloses it. Duplicate IDs are rejected.
    - Only the enveloped-signature and exclusive C14N 1.0 transforms are allowed.
    - Verification uses only `SAML2_IDP_x509` or the certificates in fetched metadata.
    - SHA-1 is rejected unless the operator opts out explicitly.
    - The XSW 1–8 and comment-injection corpora run in CI.
  - **Conditions:** `Destination` and `Recipient` must equal the ACS URL, `Audience` the SP entity ID, and `Issuer` the IdP entity ID. `NotBefore` and `NotOnOrAfter` are enforced on `Conditions` and `SubjectConfirmationData` with bounded skew. `InResponseTo` must equal the flashed `saml2_request_id` when one is pending. Assertion IDs are remembered until expiry and rejected on replay.
  - **ACS handoff:** `POST /saml2/acs` runs without session or CSRF middleware, as in BookStack. It stores the response under a CSPRNG 16-character ID, encrypted with an `APP_KEY` AEAD, for **10 s**, bounded by entry-count (1024) and cumulative byte (16 MiB) caps with opportunistic and periodic expiry reclamation that never deletes live `saml2_replay:` entries. `GET /saml2/acs` **takes** the entry (single use) and then runs full validation in the browser's own session, so the session cookie is `SameSite=Lax`-safe. The redirect target after login must be same-origin (T7).
  - **Overrides:** `SAML2_ONELOGIN_OVERRIDES` is a typed allowlist. `strict: false`, disabling XML validation, and fingerprint-only certificates are config errors.
  - **Metadata autoload:** `SAML2_AUTOLOAD_METADATA` enforces `https://` on the initial URL and every redirect hop through `SsrUrlValidator::get_bytes_https_only` with size and time caps.
  - **Single logout:** the SLS Redirect-binding signature is checked over the raw query string, and the logout request ID is pulled once.

### T22. LDAP filter or DN injection, unauthenticated-bind bypass, cleartext downgrade, and thumbnail abuse (M5)

- **Risk:**
  - A username containing `*`, `(`, `)`, `\` or NUL rewrites `LDAP_USER_FILTER`, matching other users or enumerating the directory (RFC 4515).
  - A DN built from input injects RDNs (RFC 4514).
  - An empty password turns the user bind into an RFC 4513 unauthenticated bind, which many servers report as success. That would let anyone sign in as any user.
  - A misconfigured or stripped StartTLS sends `LDAP_PASS` and user passwords in cleartext.
  - `LDAP_TLS_INSECURE` disables certificate checks.
  - Recursive group cycles exhaust the server.
  - An oversized or malicious `thumbnailPhoto` or `jpegPhoto` value exhausts memory or attacks the image decoder.
  - `LDAP_DUMP_*` exposes directory data.
- **Mitigation:**
  - **Filters:** placeholders `{user}` and `${user}` are replaced with **every byte hex-escaped** (`\xx`), exactly like PHP `ldap_escape($value, '', 0)`, and tested against the PHP oracle.
  - **DNs:** the user bind uses only the DN the server returned from the search. OxShelf never concatenates a DN from input. Group names come from parsing DNs (`ldap_explode_dn($dn, 1)[0]` semantics), never from building them.
  - **Empty passwords:** an empty or whitespace-only password is rejected before any bind, alongside the login form's `required` validation.
  - **Transport:**
    - Encrypted transport is mandatory: `LDAP_START_TLS` defaults to `true` on `ldap://` (failing the login if StartTLS fails), and plaintext `ldap://` with `LDAP_START_TLS=false` is rejected as a configuration error. There is no cleartext mode or retry.
    - `ldaps://` uses implicit TLS through `rustls` (with `LDAP_START_TLS` defaulting to `false`), with `LDAP_TLS_CA_CERT` (canonicalized file or directory).
    - `LDAP_TLS_INSECURE` needs an explicit opt-in and logs a startup warning.
    - Bind credentials are never logged. LDAP error details are logged without passwords.
  - **Groups:** recursion is bounded (32 levels, 1024 groups) with a checked-DN set. Referrals are off unless `LDAP_FOLLOW_REFERRALS` is set.
  - **Thumbnails:** values are capped at 1 MiB, then MIME-sniffed and decoded by `laravel-rust-image` under pixel limits. Failures are logged without the payload and don't block the login.
  - **Debug dumps:** `LDAP_DUMP_USER_DETAILS` and `LDAP_DUMP_USER_GROUPS` are explicit debug-only opt-ins. Binary attributes appear as their length, and the dumps never include `LDAP_PASS`.

### T23. Socialite OAuth CSRF, pre-authentication account takeover, open redirects, and credential leakage (M5)

- **Risk:**
  - A missing or reusable OAuth2 `state` (or OAuth 1.0a temporary-credential binding) enables login CSRF. It can also attach the **attacker's** provider account to a signed-in victim through the `GET /login/service/{driver}/callback` linking path, giving the attacker persistent access to the victim's wiki account.
  - Auto-linking by email lets an attacker who controls a provider account with an unverified victim email take over the victim.
  - Auto-register plus auto-confirm on an unverified provider email defeats `registration-restrict` domain allowlists.
  - A callback or post-logout redirect taken from request input becomes an open redirect.
  - `*_APP_SECRET`, access tokens or authorization codes leak into logs, error flashes (`error_description` is echoed) or templates.
- **Mitigation:**
  - **State and PKCE:** OAuth2 drivers keep a single-use CSPRNG `state` in the server-side session and compare it exactly. They add PKCE S256 where the provider supports it. Twitter uses OAuth 1.0a with session-bound temporary credentials. The session's `social-callback` action (`login` or `register`) is pulled once, and a callback without it fails.
  - **No email linking (BookStack parity):** a provider identity binds only through `social_accounts (driver, driver_id)` or an explicit link made by a signed-in user. Registration **rejects any existing email** (`error_user_exists_different_creds`). An attacker's provider account can't attach to an existing user through matching email.
  - **Verified emails (hardening):** `<P>_AUTO_CONFIRM_EMAIL` confirms only emails the provider marks verified. With `registration-restrict` set, auto-registration needs a verified provider email. Otherwise the normal confirmation flow runs.
  - **GitHub with an organization list (T39):** with `GITHUB_ALLOWED_ORGS` set, every GitHub callback first checks organization membership, and registration takes the email from OxShelf's own lookup of GitHub's primary verified address, which then counts as provider-verified.
  - **Redirects:** the redirect URI is fixed to `<APP_URL>/login/service/<driver>/callback`. After login, the redirect goes to the same-origin intended URL (T7). Linking outcomes redirect to fixed `/my-account/auth` anchors. There is no request-controlled post-logout target.
  - **Secrets and errors:** driver secrets are redacted in `Debug` and logs. Codes and tokens never reach logs, flash messages, URLs OxShelf generates, or templates. Provider `error_description` is length-capped and HTML-escaped in the flash. Detaching requires `auth` and CSRF.

### T24. Group sync privilege escalation, lockout, and debug-dump secret exposure (M5)

- **Risk:**
  - IdP-controlled group names map to OxShelf roles, including `admin` (matched by display name `admin` when its `external_auth_id` is empty) and `public`. An attacker who can create or rename IdP groups, or craft look-alike names, can escalate. Look-alike vectors include whitespace or tab padding, case variants, a space turned into a hyphen, Unicode case folding (`İ`, `K`), escaped commas splitting one role entry into several, and PHP loose comparison of numeric strings (`"010" == "10"`).
  - With `*_REMOVE_FROM_GROUPS=true`, a missing or empty group claim strips every role, including the last administrator's `admin` role, which can lock operators out.
  - With removal off, roles granted earlier are never revoked, so an admin removed from the IdP group stays admin.
  - `*_DUMP_USER_DETAILS` and `LDAP_DUMP_USER_GROUPS` print identity data and could expose raw tokens, assertions, keys or secrets.
- **Mitigation:**
  - **Normalization:** matching uses BookStack's exact normalization with byte-strict equality. IdP groups become `replace(' ', '-', php_trim(ascii_lower(g)))`. A role's `external_auth_id` is ASCII-lowercased, split only on commas **not** preceded by `\`, then trimmed with PHP `trim` and unescaped from `\,` to `,`. Role entries aren't space-hyphenated, so `Wiki Admins` never matches. Empty `external_auth_id` falls back to the normalized `display_name`. Lowercasing is ASCII-only (no Unicode folding) and comparison is never numeric. An oracle-derived test table pins this.
  - **Operator guidance:** operators should set an explicit, non-guessable `external_auth_id` on the `admin` role whenever group sync is on, because by default it matches any IdP group named `admin`. M5 documents this in the SSO operator docs and logs a warning when sync grants the `admin` role.
  - **Applying sync:** sync runs in one transaction, before the session is created, with a `JointPermissionBuilder` rebuild. `remove_from_groups` replaces the user's roles with the matched set and re-attaches the default registration role (BookStack parity). Removing `admin` from the **last** administrator is allowed but logged and audited. Recovery needs a direct role assignment, as in BookStack; M7's CLI scope tracks a recovery command. Residual roles when removal is off are documented as operator-owned.
  - **Debug dumps:** all dump flags are explicit, debug-only opt-ins that stop the login and return JSON with `Cache-Control: no-store`.
    - OIDC dumps only the **validated** claims, never the access, refresh or ID token strings, the client secret or the PKCE verifier.
    - SAML2 dumps `{id_from_idp, attrs_from_idp, attrs_after_parsing}` after validation, never the raw XML, certificates or keys.
    - LDAP dumps show binary attributes as their length and never include `LDAP_PASS`.
    - OxShelf logs a startup warning whenever any dump flag is on.

### T25. MCP confused-deputy, scope escalation, and BookStack permission bypass (M6)

- **Risk:**
  - An AI assistant holding a read-only token attempts to mutate or delete wiki content, or an initial 401 challenge coaxes a client into requesting broad write/delete scopes by default.
  - A user who holds `access-api` or whose `access-mcp` permission, email confirmation, or MFA compliance was revoked continues calling MCP tools with an existing Bearer token.
  - An MCP tool leaks private books, restricted chapters, another user's draft page, or historical page revisions to a user who holds `PageViewAll` without `RevisionViewAll`.
- **Mitigation:**
  - **Least-privilege 401 challenge:** Unauthenticated `POST /mcp` returns `401` with `WWW-Authenticate: Bearer resource_metadata="...", scope="mcp:read offline_access"` — never advertising `mcp:write` or `mcp:delete`.
  - **Explicit opt-in scopes:** Every `tools/call` enforces its required scope (`mcp:read`, `mcp:write`, or `mcp:delete`) before executing the tool; missing scopes return HTTP `403` with `error="insufficient_scope"` and the exact missing scope.
  - **Live eligibility on every request:** Bearer verification reads from the database writer and enforces `!actor.is_guest()`, `email_confirmed`, `Permission::AccessMcp`, and live `mfa_enforced` role compliance on every request; revoking `access-mcp`, confirming revocation, or deleting the user takes effect immediately.
  - **Exact BookStack permission parity:** Every tool delegates to OxShelf's visibility-checked `Repository` queries (`JointPermission` / `PermissionApplicator`). `list_page_revisions`, `get_page_revision`, and `restore_page_revision` separately require `Permission::RevisionViewAll` in addition to `PageView`.

### T26. OAuth 2.1 client impersonation, look-alike phishing, clickjacking, and callback hijacking (M6)

- **Risk:**
  - An unreviewed or malicious MCP client registers via DCR/CIMD claiming to be "Claude", "ChatGPT", "C-l-a-u-d-e", "OxShelf", or the wiki's `APP_NAME` (including Unicode confusable characters) to phish approval.
  - An attacker frames `/oauth/approve/{id}` to clickjack consent, or tampers with `redirect_uri` / removes a callback from a CIMD document mid-approval to divert authorization codes.
  - Errors before client and callback verification redirect to attacker-controlled URIs.
- **Mitigation:**
  - **Verified identity & look-alike defense:** Approval uses `laravel-rust-mcp-oauth::protocol::known_clients::identify` and `names::lookalike_of` (Unicode confusable folding + protected names `"OxShelf"`, `"BookStack"`, `APP_NAME`, and built-in known clients) to classify apps as `Verified`, `LocalProgram`, `Unreviewed`, or `Lookalike`, showing explicit cancel warnings for look-alikes and labeling local/unreviewed claims separately.
  - **Exact callback & transaction re-checks:** `redirect_uri` must match a registered callback exactly (`redirect_uri::matches`); invalid client/callback errors render a local problem page without redirecting. Both `decide_pending` and `exchange_code` lock the client row and re-verify the callback is still registered inside the transaction; concurrent CIMD refreshes intersect callbacks when versions conflict.
  - **Browser & CSRF defenses:** `/oauth/approve/{id}` requires OxShelf's full login + MFA gate, protects POST decisions with OxShelf's CSRF token, limits approvals per account (`MCP_OAUTH_APPROVALS_PER_HOUR`), emits `Content-Security-Policy: frame-ancestors 'none'`, `X-Frame-Options: DENY`, `Cache-Control: private, no-store`, and `Referrer-Policy: same-origin`, and includes RFC 9207 `iss` on callback redirects.

### T27. Authorization code replay, refresh token theft, and database credential exposure (M6)

- **Risk:**
  - Stolen authorization codes or rotated refresh tokens are replayed to mint unauthorized sessions, or a database read leak exposes live Bearer tokens.
  - An admin MFA reset invalidates browser sessions while leaving an attacker's MCP OAuth grants alive.
  - A transient database outage returning `401` forces legitimate clients to drop valid tokens.
- **Mitigation:**
  - **PKCE S256 & single-use codes:** PKCE S256 is mandatory; codes live 5 minutes, bind client + redirect URI + challenge + resource + scopes, and a second exchange revokes every token issued from that code.
  - **Rotating refresh tokens with replay detection:** Every refresh rotates the token pair; reuse outside the configured retry grace window (`MCP_OAUTH_REFRESH_GRACE`, default 120 s) revokes the entire grant and all its tokens.
  - **Digest-only storage & revocation:** 256-bit prefixed tokens (`oxshelf_at_`, `oxshelf_rt_`, `oxshelf_ac_`) are stored only as SHA-256 hex digests and redacted in `Debug`/logs. RFC 7009 `/oauth/revoke` requires matching `client_id` + live token; `/my-account/auth` lets users revoke connections immediately; admin MFA reset revokes all active MCP grants for the target user; DB outages on `/mcp` return `503` + `Retry-After: 5`.

### T28. CIMD SSRF and DNS rebinding against `/mcp` (M6)

- **Risk:**
  - Attacker-supplied `client_id` metadata URLs probe internal services, private IPs, or non-443 ports, or flood outbound fetches.
  - Malicious web pages in a user's browser issue cross-origin or DNS-rebound requests to a local/intranet `/mcp` endpoint.
- **Mitigation:**
  - **Hardened CIMD fetching:** Per-IP authorization rate limiting (`MCP_OAUTH_AUTHORIZATIONS_PER_HOUR`) runs before any fetch. Metadata fetches use `laravel-rust-mcp-oauth::fetch::HttpDocuments` (HTTPS port 443 only, public IPs only checked post-DNS with pinned socket connections, zero redirects, zero proxies/cookies, 5 s timeout, 10 KiB cap).
  - **Origin & preflight defense:** `/mcp` rejects any request carrying a browser `Origin` header other than `APP_URL`'s origin or `MCP_ALLOWED_ORIGINS`, answers `OPTIONS` cleanly with strict CORS only for allowed origins, and advertises URLs solely from `APP_URL` (never request `Host`).

### T29. Silent overwrites by autonomous agents (M6)

- **Risk:**
  - An agent reads a page, reasons for several seconds while a human or another agent edits the page, and writes stale content back, silently clobbering the concurrent edit.
- **Mitigation:**
  - **Mandatory optimistic concurrency:** `update_page` and `restore_page_revision` require `expected_revision_count` and verify `page.revision_count == expected` under `lock_domain` before writing. Mismatches abort with `DomainError::Conflict` and return the current `revision_count` and `updated_at` without modifying the page or appending a revision.

### T30. Client/agent attribution spoofing and audit evasion (M6)

- **Risk:**
  - An untrusted MCP client passes a forged `"by Claude"` changelog summary, or registers an unverified client named `"Claude"`, to disguise automated edits in revision history or the audit log.
  - Revoking a grant erases historical proof of which agent performed past edits.
- **Mitigation:**
  - **Server-derived immutable attribution:** Revision and activity attribution rows (`{prefix}mcp_revision_attributions`, `{prefix}mcp_activity_attributions`) are populated exclusively via task-local `McpAttribution` from the verified grant and client record, independent of tool arguments.
  - **Trust-level labeling & retention:** Attribution records store `client_verdict`, `client_host`, `client_name`, `client_id`, and `client_family`, explicitly marking non-verified/look-alike clients as unverified with their host. `grant_id` uses `ON DELETE SET NULL` so historical `"by <agent> on behalf of <user>"` records survive grant revocation and pruning.

### T31. Prompt injection and data exfiltration bounds in MCP tool responses (M6)

- **Risk:**
  - Malicious wiki content instructs an agent to exfiltrate private wiki pages, read arbitrary files/URLs, or exhaust memory via unbounded search/list responses.
- **Mitigation:**
  - **Bounded read-only projections:** All MCP list/search tools enforce hard pagination limits (max 50 items per page) and BookStack's visibility filters; no MCP tool performs arbitrary outbound HTTP fetches or filesystem reads; all HTML/Markdown inputs pass through OxShelf's existing HTML purifier (`ContentOptions::prepare`).

### T32. Maintenance CLI SQL/collation downgrade, Zip Slip, SSRF, and MFA reset bypass (M7)

- **Risk:**
  - `bookstack:update-url` interpolating URLs into raw SQL or ignoring `DB_TABLE_PREFIX` could corrupt or inject SQL into the database.
  - `bookstack:db-utf8mb4` blindly emitting `CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci` on `users` or `mcp_*` tables would silently downgrade `users.external_auth_id` (`utf8mb4_bin`) and OAuth binary identifiers (`utf8mb4_nopad_bin` / `utf8mb4_0900_bin`), breaking exact-byte SSO/OAuth isolation.
  - `bookstack:reset-mfa` deleting only `mfa_values` without bumping `user:{id}:security_epoch` or revoking MCP grants would allow in-flight browser sessions, concurrent MFA enrollments, or OAuth tokens to survive an emergency CLI reset.
  - `bookstack:install-module` fetching untrusted URLs or extracting untrusted ZIP archives could trigger SSRF, Zip Slip path traversal, symlink escape, decompression bombs, or silent reliance on unexecuted PHP `functions.php`.
  - `bookstack:refresh-avatar` fetching unvalidated avatar URLs could trigger SSRF or store polyglot files; `bookstack:create-admin` or `oxshelf:migrate-from-bookstack` could print plaintext credentials or `APP_KEY`/MFA secrets to stdout/logs.
- **Mitigation:**
  - `bookstack:update-url` validates HTTP(S) URLs and rejects raw double quotes, backslashes, whitespace, and control characters. It uses parameterized SQL for plain fields and replaces only decoded string values within JSON settings before re-encoding them. It honors `DB_TABLE_PREFIX`.
  - `bookstack:db-utf8mb4` backtick-escapes identifiers, preserves `users.external_auth_id` as `utf8mb4_bin` immediately after `users` conversion, and excludes binary-collated `mcp_*` tables.
  - `bookstack:reset-mfa` uses the exact domain-locked `reset_user_mfa` transaction (`lock_domain` → `users FOR UPDATE` → `security_epoch` bump → `mfa_values` delete → active MCP grant revocation → `user_mfa_reset` audit). `bookstack:clear-activity` uses transactional `DELETE` so `mcp_activity_attributions` cascades cleanly.
  - `bookstack:install-module` enforces `https://` + DNS-pinned `SsrUrlValidator`, strict ZIP validation (rejecting `..`, absolute paths, backslashes, NUL, symlinks, entry/decompressed byte caps), confined `O_NOFOLLOW` extraction under `themes/<APP_THEME>/modules/`, and explicit PHP-only warnings.
  - `bookstack:refresh-avatar` uses DNS-pinned `SsrUrlValidator` and `laravel-rust-image` decoding; `bookstack:create-admin` requires at least eight Unicode characters, at most 71 UTF-8 bytes, and no NUL. It hides typed passwords on Unix terminals and prints a generated password only when `--generate-password` is requested; `oxshelf:migrate-from-bookstack` never outputs secrets, passwords, or decrypted MFA values.

### T33. BookStack → OxShelf upgrade corruption, prefix/ID collisions, and legacy MFA data loss (M7)

- **Risk:**
  - Running OxShelf against a misconfigured or partially migrated BookStack database (wrong `DB_TABLE_PREFIX`, wrong `APP_KEY`, missing tables, unsupported Postgres/SQLite driver) could fail mid-upgrade, misattribute overlapping numeric entity IDs across `bookshelf`/`book`/`chapter`/`page`, leak `local_secure_restricted` images, or silently break legacy MFA enrollments.
- **Mitigation:**
  - `oxshelf:migrate-from-bookstack` defaults to read-only `--dry-run`, rejects unsupported engines before any write (requires MySQL 8.0+ or MariaDB 10.6+ with the MCP binary collation), verifies all 41 baseline tables + 103-row `migrations` ledger + `users.external_auth_id` binary collation, audits legacy vs `v1` vs unreadable `mfa_values` rows against `APP_KEY` before `--apply`, and executes additive `{prefix}oxshelf_migrations` idempotently without modifying BookStack's 41 tables.
  - End-to-end sequential upgrade rehearsal tests (both live PHP `oxshelf-bookstack-oracle:v26.09.3` and CI Rust suite) verify `DB_TABLE_PREFIX`, overlapping IDs, non-UTC timezones, `local_secure_restricted` image authorization, legacy MFA login + one-way `v1` rewrite, and one-time `access-mcp` seeding.

### T34. Utility endpoint information disclosure, XML injection, and session pollution (M7)

- **Risk:**
  - `GET /status` could leak internal database/cache error details or create an unbounded number of stray session files on every load-balancer probe.
  - `GET /opensearch.xml` could allow XML injection via `app-name` or `app-icon*` settings; `GET /manifest.json` could mutate visitor session history; `GET /licenses` could follow symlinks or emit inline scripts violating CSP.
- **Mitigation:**
  - `GET /status` returns only boolean flags `{"database", "cache", "session"}` with `Cache-Control: no-store` (never error messages), cleans up its ephemeral cache key and ephemeral session probe file immediately without sending `Set-Cookie`, and bypasses normal visitor session creation.
  - `GET /opensearch.xml` XML-escapes every interpolated setting and URL; `GET /manifest.json` runs statelessly without starting a session; `GET /robots.txt` defaults closed (`Disallow: /`) unless `ALLOW_ROBOTS=true` or `app-public=true`; `GET /licenses` reads files strictly via confined `O_NOFOLLOW` paths with CSP nonces.

### T35. Untrusted parser panics, DoS, and memory exhaustion (M7)

- **Risk:**
  - Crafted inputs reaching OxShelf's custom parsers (legacy Laravel MFA envelopes, search queries, `{{@id}}` page includes, cross-links, ZIP import archives, HTTP `Range`/MIME headers, REST listing queries, SSR URL allowlist patterns, IdP group-sync strings, and URL/redirect confinement helpers) could trigger panics, quadratic backtracking, or unbounded allocations.
- **Mitigation:**
  - All 20 untrusted parser boundaries (including PDF SVG sanitization in `svg_sanitizer`) have dedicated `libfuzzer-sys` fuzz targets in `fuzz/fuzz_targets/` with committed valid, boundary, and adversarial seed corpora in `fuzz/corpus/` replayed in CI (`crates/oxshelf-core/tests/fuzz_corpora.rs`), combined with `#![forbid(unsafe_code)]` and `clippy::unwrap_used`/`expect_used = "deny"`.

### T36. Embedded runtime asset extraction tampering and path escape (M8)

- **Risk:**
  - Extracting the single-binary embedded BookStack runtime archive (`lang/`, `resources/`, `public/`) into a shared temporary location could allow symlink/TOCTOU hijacking by local unprivileged processes, path traversal out of the staging root, or resource exhaustion if archive bounds were unchecked.
- **Mitigation:**
  - `oxshelf::RuntimeAssets` extracts only into a freshly created process-private `0700` directory (`tempfile::Builder`), validates every archive member is a normalized relative regular file under `lang/`, `resources/`, or `public/` (rejecting absolute paths, `..`, backslashes, NUL bytes, symlinks, and device entries), enforces hard entry-count and total-byte caps, writes files with `0600` permissions, and removes the temporary staging directory on drop. Operator-owned `.env`, `storage/`, `public/uploads/`, and `themes/` remain strictly under `data_dir` (`OXSHELF_DATA_DIR` or `.`).

### T37. OpenTelemetry header leakage and endpoint SSRF/misconfiguration (M8)

- **Risk:**
  - `OTEL_EXPORTER_OTLP_HEADERS` and `OTEL_EXPORTER_OTLP_TRACES_HEADERS` often carry API keys or bearer tokens; printing them in `Debug` logs or startup errors would leak collector credentials. Accepting arbitrary schemes or credential-bearing URLs in `OTEL_EXPORTER_OTLP_*ENDPOINT` could misroute telemetry or expose secrets in URLs.
- **Mitigation:**
  - `OtelConfig` redacts header values in `Debug`, disables export completely (zero outbound traffic) unless an explicit `http://` or `https://` endpoint is configured and neither `OTEL_SDK_DISABLED=true` nor `OTEL_TRACES_EXPORTER=none` is set, rejects embedded userinfo/passwords or non-HTTP(S) schemes in OTLP endpoints, validates `OTEL_TRACES_SAMPLER` names and `[0.0, 1.0]` ratios at startup, and configures the OTLP HTTP exporter client with `reqwest::redirect::Policy::none()` so 307/308 redirects cannot forward trace payloads or collector credentials to another origin.

### T38. Span PII/secret disclosure and `--healthcheck` target abuse (M8)

- **Risk:**
  - HTTP request tracing spans recording raw query strings, `Cookie` / `Authorization` headers, or request bodies would exfiltrate session tokens, API keys, password reset tokens, or OAuth authorization codes into external trace collectors.
  - A `--healthcheck` command accepting arbitrary `OXSHELF_LISTEN` targets could be tricked into probing non-local hosts.
- **Mitigation:**
  - OxShelf's HTTP tracing middleware records only `http.request.method`, `url.path` (without query strings), and `http.response.status_code`, omits `/status` liveness probes, redacts the credential segments of reset, invitation, confirmation, and OAuth approval URLs, and never records headers, cookies, query values, or bodies.
  - `--healthcheck` resolves `OXSHELF_LISTEN` strictly to a loopback socket address (rewriting `0.0.0.0` to `127.0.0.1` and `::` to `::1`, and rejecting any non-loopback address), disables redirects, and enforces a bounded 3-second timeout.

### T39. GitHub organization sign-in bypass, stale membership, password surface in GitHub-only mode, and the sign-in code (beyond BookStack; ADR 0018)

- **Risk:**
  - A GitHub account outside the listed organizations signs in, through auto-registration, explicit
    registration, a link made earlier, or the link path of the callback.
  - A renamed organization's old name is registered by someone else, whose members then match the list.
  - A billing manager, an outside collaborator, or someone with a pending invitation passes as a member.
  - Someone removed from the organization keeps signing in with a `social_accounts` link made while they
    were a member, or before the list existed.
  - An ambiguous answer is read as membership: SAML SSO enforcement, OAuth App access restrictions, a rate
    limit, an outage, a timeout, a redirect, an unexpected `2xx`, a duplicated or mistyped JSON field, or an
    ID compared as a float or a string.
  - A refusal loops through GitHub forever when auto-initiation is on.
  - In GitHub-only mode, a password route still signs someone in, recovers an account or creates one: the
    `POST /login` form, registration, explicit social registration, password reset, invite redemption, or
    an admin invitation.
  - A closed route still parses the body, consumes the throttle or sends mail.
  - Someone removed from the organization stays signed in, because `SESSION_LIFETIME` slides with every
    request. The cause may be a session from before the mode, evidence lost while MFA is pending, or a
    request path that skips the shared session check.
  - The GitHub access token leaks into logs, errors, flash messages, the session or HTML.
  - The sign-in code is forged, replayed, redeemed twice at once, or leaks through a URL, a `Referer`, a
    proxy log or a link previewer.
- **Mitigation:**
  - **Membership check on every callback:** before sign-in, linking or registration, OxShelf sends
    `GET /user/memberships/orgs/{name}` for each listed organization, under one 10 s deadline.
  - **What it accepts:** only `200` with a typed body (duplicated known fields fail), `state == "active"`,
    `role` in `admin` or `member`, an organization ID and lowercased login equal to the configured pair, and
    a `user.id` equal to the raw `/user` ID, both as `u64`. Every other answer refuses. Only an all-`404`
    result is reported as `not_member`.
  - **Configuration:** organization names are validated as GitHub logins, paired with numeric IDs the
    operator reads once, and capped at 10. The name is the only text in the API path. Startup refuses a list
    without an active GitHub driver.
  - **Refusals:** each one flashes a plain message for its reason, records an `auth_login_refused` audit
    activity and a `warn` log line, and redirects to `/login` (or to "My account" for a signed-in member
    linking GitHub). The flashed error stops auto-initiation. The
    activity is audit-only, so an outsider can't use refusals to drive outbound webhook traffic.
  - **Registration:** with the list set, it uses only the single primary and verified address from
    OxShelf's own `GET /user/emails?per_page=100`. It refuses on ambiguity, a possible further page, or
    disagreement with the driver. Matching stays by GitHub's numeric user ID, never by email (T23). The
    domain allowlist in `registration-restrict` still applies.
  - **GitHub-only mode:**
    - It needs `AUTH_METHOD=standard`, an active GitHub driver, no other social driver, and `APP_KEY`.
    - These answer `404` right after path normalization, before body parsing, CSRF, throttle and mail, for
      every method: `POST /login`, `/register`, `/register/service/*`, `/password/email`,
      `/password/reset*` and `/register/invite/*`. A pending `register` callback action is refused.
    - Admin invitations and detaching GitHub are refused. Each closed path has a test.
  - **Session evidence:** sessions carry `AuthEvidence`, which survives pending MFA and same-user rotations
    and is checked by one shared function on every cookie path. With the list set, GitHub sessions end
    `GITHUB_ORG_RECHECK_MINUTES` (default 480) after the check. With GitHub-only mode as well, sessions
    without evidence end at once, and code sessions end on the same clock.
  - **The access token** is used only to build the `Authorization` header of the two lookups. Errors carry
    status categories only, and a test asserts the token appears in no log line.
  - **The sign-in code:**
    - It is HMAC-SHA256 under an HKDF subkey of `APP_KEY`, over the user ID, expiry (15 minutes), security
      epoch and a nonce. Decoding is strict and the tag is compared in constant time.
    - It is entered in a CSRF-protected, throttled `POST /login/code` form and never appears in a URL.
    - Redemption locks the account row, checks the expiry again, and compares and bumps the epoch with a
      checked increment in one transaction. The code therefore works once, even from two sessions at once,
      and the user's other sessions end. MFA still applies.
    - Every password write (reset, accepted invitation, admin replacement, `create-admin --initial`, self-service change) and every
      MFA reset also advances the epoch, so changing a credential revokes the account's outstanding codes.
    - The route and the command exist only in GitHub-only mode. The code carries the full 256-bit tag, and the form is throttled.
  - **Default credentials:** GitHub-only mode refuses to start while BookStack's seeded administrator account still accepts BookStack's default password, so turning the mode off later can't revive a known credential.
  - **Fuzzing:** the membership, email and sign-in-code parsers have fuzz targets.

### T40. Markdown folder mirror: hostile files, path escape, identity takeover, and read-only bypass (ADR 0017)

- **Risk:**
  - Anyone who can change the mirrored folder (every committer to a docs repository) controls page bodies,
    raw HTML, front matter, link targets, file names and folder shape. Crafted files could inject script
    (stored XSS), make the walk read outside the folder through symbolic links, `..` paths or a folder
    swapped for a link mid-run, exhaust memory or time (huge files, YAML alias bombs, deep nesting, many
    links or headings, pathological purifier input), or forge an identity key to take over or move
    another page.
  - Links could be rewritten to point at the wrong page, or a base URL option could produce `javascript:`
    or credential-bearing URLs.
  - A mirrored page edited through the web UI, REST API or MCP would silently diverge from its file, or be
    overwritten on the next run; a forged request could try to bypass the read-only rule.
  - A run that fails halfway could look successful to a timer.
  - A restriction set on a mirrored chapter or page could lapse silently: a renamed or re-created folder
    would come back as new content without the restriction.
- **Mitigation:**
  - The folder is opened once as a directory handle. Every subfolder and file is opened relative to its
    parent's handle with "no follow" semantics, so no path component can be a symbolic link, and each
    opened handle's type is checked before it is read once through a bounded read. An unreadable entry
    fails the run, so a partial listing never plans deletions. Links are resolved as strings against the
    walk's index and never open a file. No command is run and no network request is made.
  - Hard limits fail the run before any write: 50,000 directory entries, 10,000 Markdown files, 2 MiB per
    Markdown file and of generated HTML per page, 256 MiB in total, 64 KiB of front matter, 1,024-byte
    paths, 17 folder levels; the report caps its lists. YAML goes through
    `laravel-rust-yaml-core` with its alias, depth and size limits; front matter must also pass
    `validate_frontmatter` (16 KiB, eight levels).
  - Bodies always pass the wiki HTML purifier, whatever the content filtering setting; input over its
    per-call limits is purified in whole top-level blocks on every read and write path, and a single block
    over the limits is purified in batches of its children inside a copy of its own start tags (eight
    levels at most), keeping only output whose wrapper path survived; generated IDs are restricted to the
    purifier's ID alphabet. Input that html5ever parses without repairs comes out byte-identical to one
    purifier pass, IDs included. Input it repairs comes out as complete purifier pieces joined only inside
    purifier-produced start tags, with IDs unique across the page, and is sanitized again in batches until
    the bytes stop changing (at most three more passes); it is then accepted only when the joined bytes,
    parsed once in the reader's context, give the same tree as the accepted pieces, and refused otherwise.
    Every batched page is also stored only when the read preparation returns exactly the bytes about to be
    stored, so a join cannot change between write and read.
    Whether the whole page is inside the purifier's policy is not checked separately: the purifier has no
    validate-only entry point yet, and copying its private policy would drift (ADR 0017, section 6).
  - Fragments resolve only against IDs that survive purification, so no link points at an anchor the
    stored page lacks.
  - Identity keys are namespaced (`id:`, `path:`, `chapter:`, `folder:`), duplicates fail the run, exact
    matches are reserved before any fallback, and a record is matched at most once. The mirror only touches entities recorded in its own tables, inside the one book it claimed;
    claiming requires an existing, empty book whose permissions the operator set beforehand.
  - Base URLs must be absolute `http`/`https` URLs without user information, query or fragment; joined
    URLs must keep the base's origin and still pass the purifier's scheme filter. Path segments are decoded
    once and an encoded separator is rejected. Unresolved links lose their `href`.
  - The read-only check runs inside each mutation's transaction after its ordinary authorization (so an
    unauthorized caller never learns a source path), administrators included; only the mirror's
    crate-private repository flag bypasses it. Domain tests cover the write operations (sorting, media,
    revisions, metadata, trash, hierarchy, imports); REST and MCP tests cover representative writes over
    each transport.
  - Renamed folders keep their chapter or folder page (and its permissions) by matching where their files
    came from; a run that would remove content with its own entity permissions fails closed unless
    `--allow-restricted-removal` is given.
  - Each run plans fully before writing, then applies in one domain transaction under the domain lock after
    reloading the state and planning again if it changed, so runs, `mirror:detach` and other writers never
    interleave and a failure rolls everything back with a non-zero exit. The first run claims the book even
    for an empty folder.
  - `mirror_document` and `mirror_front_matter` fuzz targets with committed corpora cover the front matter
    splitter and YAML mapping, heading slugs and ID encoding, anchor rewriting and link resolution;
    `wiki_purifier_batches` compares batched sanitizing with one purifier pass.

## 4. Residual risks and non-goals (M8 / v1 release scope)

- M4 covers HTML/PDF/Markdown/Plaintext/ZIP exports, portable ZIP import, `laravel-rust-htmldiff` visual revision diffs, all 53 locales with guest auto-detection, the Visual Theme System (`themes/<APP_THEME>/`, modules, `/theme/{theme}/{path}`, `CustomHtmlHeadContentProvider`, `ViewBlock`), and `oxshelf theme-migrate --preflight`.
- M5 (T19–T24, ADR 0009) covers TOTP and backup-code MFA, OIDC, Socialite, LDAP, SAML2 and group sync. Residual M5 risks:
  - The `mfa_values` migration is one-way, so rolling back to BookStack needs MFA re-enrollment.
  - IdP-initiated SAML2 responses (no pending `InResponseTo`) are accepted for BookStack parity.
  - `*_AUTO_REGISTER` registers independently of `registration-enabled`. For GitHub with `GITHUB_ALLOWED_ORGS` set, it admits only active members of the listed organizations (T39); for other drivers, and GitHub without the list, it admits any account of the provider.
  - Providers that expose no email-verified signal keep BookStack's operator-trusted email semantics.
  - Group sync can grant `admin` by name match unless operators set a distinct `external_auth_id`.
- M6 (T25–T31, ADR 0010) covers the OAuth 2.1 MCP server, `access-mcp` permission, explicit scopes, optimistic `revision_count` conflict checks, and revision/activity client attribution. Residual M6 risks:
  - Additive OxShelf tables (`oxshelf_migrations`, `mcp_*`) and the `access-mcp` permission are one-way relative to BookStack `v26.09.3`.
  - When an operator enables `MCP_OAUTH_DCR=true` or `MCP_OAUTH_CIMD=true`, users can still choose to approve an unreviewed client despite the approval page warning; operators who want strict allowlisting can disable DCR/CIMD or revoke `access-mcp`.
  - Prompt injection inside wiki content can still influence an authorized user's agent within the scopes and permissions the user explicitly approved; least-privilege `mcp:read` defaults and opt-in `mcp:write`/`mcp:delete` bound the blast radius.
- GitHub organization sign-in (T39, ADR 0018). Residual risks:
  - GitHub is the trust anchor: a compromised GitHub account that is still in a listed organization gets in. Role-enforced OxShelf MFA is the second factor under the operator's control.
  - Access already granted outlives removal from the organization: a browser session lasts until the idle timeout or the re-check time, whichever comes first, and API tokens and MCP grants last until the operator removes them.
  - `read:org` lets the OAuth App read all of a person's organization memberships. OxShelf asks only about the listed organizations and stores nothing about them.
  - Behaviour against the live GitHub API (SAML SSO, OAuth App restrictions, GitHub Apps) follows GitHub's documentation and is tested against a fake API until a live check on a private instance.
  - Anyone with shell access and `APP_KEY` can mint a sign-in code for any account. That is the same trust as database access.
  - The gate controls sign-in only. Guest access (`app-public`) and public image storage bypass it; a private wiki needs both off (ADR 0018 §9).
- The Markdown folder mirror (T40, ADR 0017) trusts the operator's choice of folder and `--user`. Hard links
  inside the folder are read like any regular file; operators should not mirror a folder that holds hard
  links to files outside it. Mirrored content is as trustworthy as the repository's committers: the purifier
  prevents script, not misleading text or links to external sites.
- Operators remain responsible for TLS termination at the reverse proxy, configuring `DB_SSL_MODE=verify_identity` (or `verify_ca`) with `DB_SSL_CA` / `MYSQL_ATTR_SSL_CA` (or a verified private tunnel) for non-loopback database transport encryption, strong `APP_KEY` generation, S3 bucket policies when `s3` storage is enabled, `ALLOWED_SSR_HOSTS` scoping in internal networks, configuring trusted executables if `EXPORT_PDF_COMMAND`/`WKHTMLTOPDF` is opted into, filesystem permissions on `themes/` and storage directories, keeping `APP_KEY` secret and stable (it protects `mfa_values` and the SAML2 handoff), trusting their configured identity providers and directory servers, and leaving every `*_DUMP_USER_DETAILS` / `LDAP_DUMP_USER_GROUPS` flag off in production.
