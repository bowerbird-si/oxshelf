# Security

Review OxShelf's trust boundaries, built-in runtime controls, operator responsibilities, and private vulnerability reporting policy.

OxShelf is a security-sensitive application handling authentication, enterprise SSO, private organizational knowledge, file uploads, REST tokens, and OAuth 2.1 MCP grants. Every workspace crate enforces `#![forbid(unsafe_code)]`, `clippy::unwrap_used = "deny"`, and `clippy::expect_used = "deny"`.

See the [Security policy](../SECURITY.md) for private vulnerability reporting and the [Threat model](../design/threat-model.md) (T1–T38) for the full threat-by-threat engineering record.

## Trust boundaries

1. **HTTP web, REST API, and MCP requests:** Untrusted input across URLs, subpath mounts, query strings, cookies, Bearer/API tokens, HTML/Markdown content, multipart uploads, webhook targets, and browser `Origin` headers.
2. **Database (`oxshelf-core`):** Parameterized `sqlx` queries over MySQL 8.0+ / MariaDB 10.6+ with strict `DB_TABLE_PREFIX` allowlist validation before identifier interpolation and exact-byte collations (`utf8mb4_bin`, `utf8mb4_0900_bin`, `utf8mb4_nopad_bin`).
3. **Filesystem:** Read-only embedded runtime assets, theme overrides, translation catalogs, file cache/sessions, uploaded images/attachments, and pending ZIP imports.
4. **Outbound network:** SMTP/Sendmail transports, webhooks, avatar fetches, remote module installs, PDF external asset fetches, OIDC/SAML2 metadata fetches, MCP CIMD fetches, and OTLP trace export.
5. **Identity providers:** OIDC issuers, SAML2 IdPs, LDAP directories, and the 10 Socialite OAuth providers — operator-configured, yet every incoming token, assertion, directory entry, and claim is treated as untrusted until verified.

## What OxShelf enforces

### URL mount, redirect confinement, CSP, and CSRF

- **Mount and redirect confinement:** `APP_URL` rejects userinfo, query strings, fragments, backslashes, `//`, and dot segments. `url()`, `relative_mount_path()`, `decode_confined_path()`, and `confine_redirect_target()` confine every generated URL and `intended`/`_return` redirect strictly inside `APP_URL`'s mount path and reject external origins, protocol-relative URLs, double-encoding, and auth-loop targets.
- **Content Security Policy and headers:** Dynamic pages emit `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`, `Cache-Control: private, no-store`, and a per-request CSP (`frame-ancestors`, `frame-src`, `style-src`, `img-src`, `base-uri 'self'`, and optional `default-src`). By default (`APP_CONTENT_FILTERING` unset and `ALLOW_CONTENT_SCRIPTS=false`, or `APP_CONTENT_FILTERING` containing `j`), OxShelf adds `script-src http: https: 'nonce-<nonce>' 'strict-dynamic'` and `object-src 'self'`; setting `ALLOW_CONTENT_SCRIPTS=true` (with `APP_CONTENT_FILTERING` unset) or removing `j` from `APP_CONTENT_FILTERING` omits both `script-src` and `object-src`. Dynamic pages emit `X-Frame-Options: SAMEORIGIN` by default, and omit `X-Frame-Options` when `ALLOWED_IFRAME_HOSTS` configures external `frame-ancestors` so allowed hosts can embed OxShelf. OAuth consent pages (`/oauth/approve/{id}`) always tighten framing to `Content-Security-Policy: frame-ancestors 'none'` and `X-Frame-Options: DENY`.
- **CSRF, body caps, and sessions:** Every state-changing web request verifies its constant-time CSRF token (`subtle`) **before** applying `_method` form overrides, enforces a 4 MiB form cap and `FILE_UPLOAD_SIZE_LIMIT` / `OXSHELF_UPLOAD_SPOOL_LIMIT_MIB` upload caps, uses `HttpOnly` and `SameSite=Lax` cookies scoped to the mount path (`Secure` on HTTPS or `SESSION_SECURE_COOKIE=true`), rotates session IDs and CSRF tokens on authentication and MFA transitions, and invalidates other sessions when credentials or `security_epoch` change.

### Authorization and REST API isolation

- **Unified permission model:** `JointPermissionBuilder` and `PermissionApplicator` enforce BookStack's 35 permission scenarios identically across web routes, search, page includes, references, tags, templates, exports, imports, REST API, and MCP tools. Zero-role accounts fail closed everywhere.
- **REST API auth precedence:** When the session cookie is present on `/api/*`, cookie auth takes precedence and rejects non-`GET` requests before any `_method` override is evaluated — returning `403` on standard routes, and `401` for cookie-authenticated `HEAD` on ZIP export routes (matching BookStack's token-required ZIP export guard). API token secrets are stored only as bcrypt hashes, checked against `APP_TIMEZONE` expiry, and throttled per user.

### DNS-pinned SSRF protection and no-redirect OTLP export

- **Webhooks, avatars, PDF fetches, and remote modules:** `SsrUrlValidator` validates `ALLOWED_SSR_HOSTS`, resolves DNS once, blocks loopback, RFC 1918 private, link-local (`169.254.0.0/16`, `fe80::/10`), ULA, CGNAT (`100.64.0.0/10`), multicast, unspecified, and IPv4-mapped IPv6 non-global addresses (unless explicitly opted in via `OXSHELF_ALLOW_INTERNAL_SSR=true` or an explicit non-wildcard host/IP entry), pins resolved socket addresses (`resolve_to_addrs`) to prevent DNS rebinding, and re-validates every redirect hop.
- **MCP CIMD fetches:** `laravel-rust-mcp-oauth::fetch::HttpDocuments` enforces HTTPS port 443 only, public IPs with pinned sockets, zero redirects, zero proxies/cookies, 5 s timeout, and a 10 KiB cap.
- **OpenTelemetry export:** Export is disabled until an explicit `http://` or `https://` endpoint is configured without embedded userinfo. Collector headers are scrubbed from raw settings, held in `Zeroizing<String>`, and redacted in `Debug`. The OTLP HTTP client sets `reqwest::redirect::Policy::none()` so `307`/`308` redirects cannot leak spans or collector headers. HTTP spans omit `/status`, query strings, cookies, `Authorization`, and bodies, and redact credential path segments under `/password/reset/`, `/register/invite/`, `/register/confirm/`, and `/oauth/approve/`.

### HTML, SVG, media, ZIP, and PDF hardening

- **HTML and SVG sanitization:** Markdown renders through `laravel-rust-markdown`, and by default (`APP_CONTENT_FILTERING` enabled) page, container, comment, and revision-diff HTML passes through `laravel-rust-purifier` allowlist sanitization. Setting `APP_CONTENT_FILTERING` to `false`, `(false)`, `0`, or empty disables write-path purification on page/entity saves (preserving submitted page/entity HTML verbatim, matching BookStack's opt-out) and disables revision-diff filtering; comment writes always sanitize through `laravel-rust-purifier` regardless of `APP_CONTENT_FILTERING`. `CustomHtmlHeadContentProvider::for_export()` strips scripts, iframes, SVG/MathML, forms, active URLs, and module head fragments from exports, and PDF exports sanitize embedded SVG assets through `oxshelf_core::exports::svg::sanitize` before rendering.
- **Media and attachments:** `local_secure_restricted` maps image and thumbnail requests back to their `images` row and checks `View` permission on the owning entity (`404` when unauthorized). `WebSafeMimeSniffer` sniffs magic bytes from the file prefix (even on `Range` requests), downgrades HTML/SVG/XML/unknown payloads to `text/plain` or `application/octet-stream`, sets `X-Content-Type-Options: nosniff`, and defaults to `Content-Disposition: attachment`. Uploaded images are decoded within bounds via `laravel-rust-image`.
- **Portable ZIP import:** Rejects symlinks, absolute paths, `..`, backslashes, and NUL bytes; validates declared cumulative sizes and enforces actual streaming decompressed limits (`Read::take`: `data.json <= FILE_UPLOAD_SIZE_LIMIT`, each member `<= FILE_UPLOAD_SIZE_LIMIT`, cumulative extracted `<= 5 * FILE_UPLOAD_SIZE_LIMIT`); rolls back DB rows and removes newly written files on failure.
- **PDF exports:** Built-in `laravel-rust-pdf` pre-approves confined local assets and authorized uploads before rendering and blocks remote fetches unless `ALLOW_UNTRUSTED_SERVER_FETCHING=true`. Optional `EXPORT_PDF_COMMAND` and `WKHTMLTOPDF` run via direct argv without `sh -c` inside a `0700` per-invocation temporary directory; when untrusted fetching is disabled, OxShelf inlines approved local assets and strips unresolved external/file references before invoking `EXPORT_PDF_COMMAND`.

### MFA, SSO, and MCP OAuth 2.1 controls

- **MFA:** Legacy BookStack `mfa_values` rows are verified with a constant-time HMAC check and parsed strictly against `s:<len>:"<bytes>";` (bounded to 8 KiB, never PHP `unserialize`), then rewritten one-way to AES-256-GCM (`oxshelf-mfa:v1:`) with user/method associated data. TOTP enforces strictly increasing `last_step` under a row lock; backup codes deduplicate and consume atomically; `MfaVerificationLimiter` locks out and clears partial logins after 5 user or 60 IP attempts per minute.
- **SSO:** OIDC defaults `OIDC_ALLOWED_ALGS` to `RS256` (rejecting `none` and `HS*`), binds a session nonce, and requires `https://` including `jwks_uri`. SAML2 disables DTDs/external entities, enforces exclusive C14N and consumed-element signature references (XSW 1–8), rejects SHA-1, encrypts the 10 s single-use ACS handoff with `APP_KEY`, and enforces a strict `SAML2_ONELOGIN_OVERRIDES` allowlist. LDAP requires StartTLS or LDAPS over `rustls`, rejects empty passwords, and full-byte hex-escapes `{user}` filters. Socialite requires provider-verified emails for auto-confirm and never auto-links accounts by email. `GroupSyncService` uses strict byte equality.
- **MCP OAuth 2.1:** Enforces HTTPS outside `local`/`testing`, mandatory PKCE S256, SHA-256 digest-only token storage, rotating refresh tokens with replay revocation, live `access-mcp`/MFA/email-confirmation checks, read-only default 401 challenges, optimistic `expected_revision_count`, look-alike client warnings, and immutable server-derived attribution.

### Filesystem confinement, private staging, and fuzzing

- **`O_NOFOLLOW` confinement:** Static assets, icons, `.blade.html` views, translation catalogs, local uploads, and `themes/<APP_THEME>/` open files descriptor-relatively with `O_NOFOLLOW` on Unix and reject symlinks across platforms.
- **Private `0700` runtime staging:** Embedded runtime assets extract into a freshly created process-private `0700` directory with `0600` files, rejecting traversal paths, non-regular entries, and exceeding entry-count (`4096`) or total-size (`32 MiB`) caps.
- **Parser fuzzing:** All 11 untrusted parser boundaries (`mfa_legacy_envelope`, `search_options`, `page_includes`, `cross_links`, `zip_import_reader`, `http_range_mime`, `listing_query`, `ssr_url_validator`, `group_sync_matching`, `url_mount_confinement`, `svg_sanitizer`) have libFuzzer targets and committed corpora replayed in CI.

## Operator responsibilities

OxShelf enforces application-level controls, while deployment operators remain responsible for:

- **TLS termination and database transport:** Terminate HTTPS at your reverse proxy with modern TLS. For non-loopback MySQL/MariaDB connections, enforce verified TLS with `DB_SSL_MODE=verify_identity` (or `verify_ca`) and `DB_SSL_CA` / `MYSQL_ATTR_SSL_CA`, or route traffic over a mutually authenticated private tunnel (for example WireGuard or mTLS). When neither `DB_SSL_MODE` nor a CA bundle is configured, the underlying SQLx driver defaults to `preferred`, which permits plaintext fallback.
- **Secret hygiene:** Generate a strong 32-byte `APP_KEY` and keep it stable and private (losing `APP_KEY` makes existing `mfa_values` unreadable). Keep `.env` readable only by the OxShelf service user (`0600`).
- **Filesystem permissions:** Ensure `OXSHELF_DATA_DIR`, `storage/`, `public/uploads/`, `themes/`, and their ancestor directories are owned by the OxShelf service user with no untrusted symlinks.
- **Admin group sync hardening:** When `*_USER_TO_GROUPS=true`, set a distinct, non-guessable `external_auth_id` on the `admin` role; otherwise an empty `external_auth_id` falls back to matching an IdP group named `admin`.
- **Production debug flags:** Keep `OIDC_DUMP_USER_DETAILS`, `SAML2_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_GROUPS`, and `LDAP_TLS_INSECURE` set to `false` in production.
- **External integrations:** Scope `ALLOWED_SSR_HOSTS` tightly on internal networks, keep `OXSHELF_ALLOW_INTERNAL_SSR=false` and `ALLOW_UNTRUSTED_SERVER_FETCHING=false` unless required, configure strict S3 bucket policies when using `s3` storage, vet any executable configured in `EXPORT_PDF_COMMAND` or `WKHTMLTOPDF`, and disable `MCP_OAUTH_DCR` / `MCP_OAUTH_CIMD` or revoke `access-mcp` if your policy forbids user-approved MCP clients.

## Reporting vulnerabilities

Report security vulnerabilities privately through GitHub's **Security -> Report a vulnerability** workflow as described in [`SECURITY.md`](../SECURITY.md). Do not open public issues for security bugs.
