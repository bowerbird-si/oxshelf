# Configuration

Configure OxShelf with BookStack-compatible `.env` keys and process environment variables, including defaults and validation errors.

OxShelf reads `<OXSHELF_DATA_DIR>/.env` (if present) and merges the process environment on top so process variables always override `.env`. Missing `.env` files are allowed for environment-only deployments; malformed `.env` files fail startup with `ConfigError::Dotenv`.

Startup-validated boolean settings accept `true`, `(true)`, or `1` to enable a flag and `false`, `(false)`, or `0` to disable it, rejecting any other string with `ConfigError::Invalid("<KEY>")`. Four runtime-evaluated flags follow BookStack's lax evaluation instead of failing startup: `SESSION_SECURE_COOKIE`, `APP_DEFAULT_DARK_MODE`, and `ALLOW_CONTENT_SCRIPTS` evaluate unrecognized strings as `false`, while `APP_CONTENT_FILTERING` treats `""`, `false`, `(false)`, or `0` as disabled and otherwise enables write filtering (passing letter flags such as `j`, `h`, `f`, `a` to CSP and revision-diff filters). Secret values (`APP_KEY`, `DB_PASSWORD`, `MAIL_PASSWORD`, `LDAP_PASS`, `OIDC_CLIENT_SECRET`, `SAML2_SP_x509_KEY`, `SAML2_ONELOGIN_OVERRIDES`, Socialite `*_APP_SECRET`, `EMBEDDINGS_API_KEY`, and `OTEL_EXPORTER_OTLP_*HEADERS`) are redacted in `Debug` output and never printed in error messages.

## Core application and URL mount

A typical production core and verified MySQL/MariaDB TLS configuration:

```dotenv
APP_ENV=production
APP_URL=https://wiki.example.test/kb
APP_KEY=base64:<32-byte-base64-key>
APP_TIMEZONE=UTC

OXSHELF_LISTEN=127.0.0.1:8080
SESSION_SECURE_COOKIE=true

DB_CONNECTION=mysql
DB_HOST=db.internal
DB_PORT=3306
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_PASSWORD=<db-password>
DB_SSL_MODE=verify_identity
DB_SSL_CA=/srv/oxshelf/db-ca.pem
```

| Key | Default | Notes |
| --- | --- | --- |
| `APP_ENV` | `production` | Unset or blank defaults to `production`. Non-`local`/non-`testing` environments enforce HTTPS for `APP_URL` when `MCP_ENABLED=true`. `demo` enables demo restrictions on admin API endpoints. |
| `APP_URL` | `http://localhost` | Must be canonical `http://` or `https://` with a host, no userinfo, no query or fragment, no backslashes or percent-encoded path tricks, no `//`, and no `.` or `..` segments. Its path becomes both the URL base and the router mount prefix (for example `/kb`). |
| `APP_NAME` | `BookStack` (in DB settings) | Used as a fallback OpenTelemetry service name and protected against MCP look-alike client names. |
| `APP_KEY` | unset | 32-byte key as `base64:<44 chars>` or 32 raw bytes. Required for MFA (`mfa_values`), SAML2 ACS handoffs, and signed webhook secret encryption and one-time reveals. Invalid lengths or base64 return `ConfigError::Invalid("APP_KEY")`. |
| `APP_TIMEZONE` | `UTC` | IANA timezone name (validated via `jiff`) used for calendar dates and API token expiry checks. |
| `APP_DISPLAY_TIMEZONE` | `APP_TIMEZONE` | IANA timezone name for displayed timestamps. |
| `APP_LANG` | `en` | Default locale code across the 53 bundled BookStack catalogs. |
| `APP_AUTO_LANG_PUBLIC` | `true` | Negotiates guest locale from `Accept-Language` using exact tag canonicalization (no implicit primary-subtag fallback). |
| `APP_DEFAULT_DARK_MODE` | `false` | Default dark-mode state for guests, users without a preference, and `/manifest.json`. |
| `APP_VIEWS_BOOKS` | unset | Default view layout (`list` or `grid`) for books when no setting overrides it. |
| `APP_VIEWS_BOOKSHELF` | unset | Default view layout for individual shelves. |
| `APP_VIEWS_BOOKSHELVES` | unset | Default view layout for the shelves list. |
| `ALLOW_ROBOTS` | unset | Forces `/robots.txt` to allow (`true`) or disallow (`false`) crawlers; when unset, follows the `app-public` database setting. |
| `DISABLE_EXTERNAL_SERVICES` | `false` | Disables default Gravatar avatar fetching (`AVATAR_URL` unset) and default draw.io embed URL (`DRAWIO` unset). |
| `AVATAR_FETCH` | `true` | Enables or disables external avatar fetching for `bookstack:refresh-avatar` and new users. |
| `AVATAR_URL` | Gravatar template (unless external services disabled) | Custom avatar URL template supporting `${hash}` and `${size}`; set to `false` or `0` to disable. |
| `BCRYPT_ROUNDS` | `12` | Password hashing cost for `$2y$` bcrypt hashes (valid bcrypt cost range). |
| `RECYCLE_BIN_LIFETIME` | `30` | Days before trashed items are eligible for automatic clearing during REST API entity deletions (database setting `recycle-bin-lifetime` takes precedence; there is no background auto-purge daemon). |
| `IP_ADDRESS_PRECISION` | `4` | Clamped to `0..=4`; controls IPv4/IPv6 octet/group retention in `activities.ip` (`0` masks fully, `4` keeps full address). |

## Database

| Key | Default | Notes |
| --- | --- | --- |
| `DB_CONNECTION` | `mysql` | Accepts `mysql`, `mariadb`, `pgsql` / `postgres` / `postgresql`, or `sqlite` (case-insensitive; unset defaults to `mysql`). Any other value returns `ConfigError::DatabaseDriver`. |
| `DB_HOST` | `127.0.0.1` | Hostname, IPv4, IPv6, or BookStack `host:port` / `[::1]:port` syntax for MySQL, MariaDB, and PostgreSQL. Ignored for `sqlite`. An inline port in `DB_HOST` overrides `DB_PORT`. |
| `DB_PORT` | `3306` (`5432` for PostgreSQL) | Positive 16-bit TCP port (`1..=65535`). Ignored for `sqlite`. |
| `DB_SOCKET` | unset | Optional Unix socket path (or socket directory for PostgreSQL); takes precedence over TCP `DB_HOST`/`DB_PORT` when non-empty. Ignored for `sqlite`. |
| `DB_DATABASE` | `bookstack` (`oxshelf.sqlite` for SQLite) | Target MySQL 8.0+, MariaDB 10.6+, or PostgreSQL 15+ database name, or filesystem path to the SQLite database file (in-memory `:memory:` paths are rejected for server deployments). |
| `DB_USERNAME` | `bookstack` | Database account username for MySQL, MariaDB, and PostgreSQL. Ignored for `sqlite`. |
| `DB_PASSWORD` | empty | Database account password for MySQL, MariaDB, and PostgreSQL. Ignored for `sqlite`. |
| `DB_TABLE_PREFIX` | empty | ASCII letters, digits, and `_` only, sized so the longest prefixed foreign-key identifier (`permission_role_permission_id_foreign`) fits within MySQL's 64-byte identifier limit. Invalid values return `ConfigError::Prefix(InvalidPrefix)`. |
| `DB_SSL_MODE` | `verify_ca` when `DB_SSL_CA` is set (or `MYSQL_ATTR_SSL_CA` on MySQL/MariaDB), else `preferred` | Transport security mode for MySQL, MariaDB, and PostgreSQL: `disabled`, `preferred`, `required`, `verify_ca`, or `verify_identity` (case-insensitive, `-` and `_` accepted). Set `verify_identity` (or `verify_ca`) on remote networks; `preferred` permits plaintext fallback. `disabled` cannot be combined with a CA path. Ignored for `sqlite`. Invalid values return `ConfigError::Invalid("DB_SSL_MODE")`. |
| `DB_SSL_CA` | unset | Path to a PEM CA certificate bundle used to verify the MySQL, MariaDB, or PostgreSQL server certificate. Setting `DB_SSL_CA` without `DB_SSL_MODE` defaults TLS mode to `verify_ca`. Ignored for `sqlite`. |
| `MYSQL_ATTR_SSL_CA` | unset | BookStack alias for `DB_SSL_CA` on MySQL and MariaDB only (`DB_SSL_CA` takes precedence when both are set; ignored for PostgreSQL and SQLite). |

## Listener, data directory, cache, sessions, and logs

| Key | Default | Notes |
| --- | --- | --- |
| `OXSHELF_LISTEN` | `127.0.0.1:8080` | Socket address (`ip:port`) bound by `oxshelf serve` and probed by `oxshelf --healthcheck`. Wildcard addresses (`0.0.0.0`, `::`) are normalized to loopback during `--healthcheck`; non-loopback non-wildcard addresses are rejected by `--healthcheck`. |
| `OXSHELF_DATA_DIR` | `.` | Process environment variable specifying the deployment state directory containing `.env`, `storage/`, `public/uploads/`, and `themes/`. |
| `CACHE_DRIVER` | `file` | Supports `file` (`<data_dir>/storage/framework/cache/data`) and `array` (in-memory). |
| `SESSION_DRIVER` | `file` | Supports `file` (`<data_dir>/storage/framework/sessions`). |
| `SESSION_LIFETIME` | `120` | Positive session lifetime in minutes. |
| `SESSION_COOKIE_NAME` | `oxshelf_session` | Valid HTTP token cookie name used for browser sessions and `/api/*` session-over-token precedence. |
| `SESSION_SECURE_COOKIE` | `false` | Forces the `Secure` attribute on session cookies even behind HTTP local testing; HTTPS `APP_URL` also marks cookies secure. |
| `LOG_LEVEL` | framework default | Passed to Laravel for Rust logging setup (`error`, `warn`, `info`, `debug`, `trace`). |
| `LOG_CHANNEL` | framework default | Target log channel configured for `laravel-rust`. |
| `LOG_FORMAT` | framework default | Log output format passed to `laravel-rust`. |

## Media and storage modes

| Key | Default | Notes |
| --- | --- | --- |
| `STORAGE_TYPE` | `local` | Default storage mode for images and attachments: `local`, `local_secure`, `local_secure_restricted`, or `s3`. Attachments are always stored privately outside `public/`. |
| `STORAGE_IMAGE_TYPE` | `STORAGE_TYPE` | Overrides storage mode for images (`gallery`, `drawio`, covers, user avatars; `system` logos stay on the public disk). |
| `STORAGE_ATTACHMENT_TYPE` | `STORAGE_TYPE` | Overrides storage mode for file attachments. |
| `STORAGE_URL` | unset | Optional public base URL (`http://` or `https://`) for public S3 or CDN-fronted media objects. |
| `STORAGE_S3_KEY` | unset | Required when any storage mode is `s3`. ASCII alphanumeric, `-`, and `_`. |
| `STORAGE_S3_SECRET` | unset | Required when any storage mode is `s3`. Used for SigV4 request signing. |
| `STORAGE_S3_BUCKET` | unset | Required when any storage mode is `s3`. Lowercase ASCII letters, digits, `-`, and `.` (no leading/trailing `.` or `..`). |
| `STORAGE_S3_REGION` | unset | Required when any storage mode is `s3`. Lowercase ASCII letters, digits, and `-`. |
| `STORAGE_S3_ENDPOINT` | `https://s3.<region>.amazonaws.com` | Custom S3-compatible endpoint (`http://` or `https://`, no credentials/query/fragment). |
| `STORAGE_S3_USE_PATH_STYLE_ENDPOINT` | `true` for custom endpoints or dotted buckets, else `false` | Also accepts alias `STORAGE_S3_PATH_STYLE`. Controls path-style vs virtual-host bucket URLs. |
| `FILE_UPLOAD_SIZE_LIMIT` | `50` | Maximum multipart file upload budget per request in MiB (positive integer, must not exceed `OXSHELF_UPLOAD_SPOOL_LIMIT_MIB`). |
| `OXSHELF_UPLOAD_SPOOL_LIMIT_MIB` | `256` | Maximum total concurrent temporary upload spool size in MiB across active requests. |

## Mail

OxShelf accepts both BookStack's legacy key names and Laravel's newer names. No transport connects at boot.

```dotenv
MAIL_MAILER=smtp
MAIL_HOST=smtp.example.test
MAIL_PORT=587
MAIL_ENCRYPTION=starttls
MAIL_USERNAME=oxshelf-mailer
MAIL_PASSWORD=<smtp-password>
MAIL_FROM_NAME="OxShelf Wiki"
```

Set `MAIL_FROM_ADDRESS` to your verified sender mailbox (for local development without an SMTP relay, set `MAIL_MAILER=log`).

| Key | Default | Notes |
| --- | --- | --- |
| `MAIL_MAILER` / `MAIL_DRIVER` | `smtp` | Supported transports: `smtp`, `sendmail`, `array`, `log`. `MAIL_MAILER` takes precedence over `MAIL_DRIVER`. |
| `MAIL_HOST` | `smtp.mailgun.org` | SMTP relay host. |
| `MAIL_PORT` | `587` | Positive TCP port. Port `465` defaults to implicit TLS; all other ports require STARTTLS. |
| `MAIL_ENCRYPTION` | port-based TLS | `smtps` forces implicit TLS; `starttls` forces required STARTTLS; `tls` and `ssl` follow port-based defaults; `none` is permitted only for unauthenticated loopback relays (`localhost`, `127.0.0.1`, `::1`). |
| `MAIL_VERIFY_SSL` | `true` | Disabling TLS verification (`false`, `(false)`, `0`) for SMTP is rejected with `MailError::Config("MAIL_VERIFY_SSL")`. |
| `MAIL_USERNAME` / `MAIL_PASSWORD` | unset | For SMTP, both must be set together or both omitted. |
| `MAIL_FROM_ADDRESS` / `MAIL_FROM` | BookStack default placeholder | Sender mailbox address (rejects CR/LF header injection). `MAIL_FROM_ADDRESS` takes precedence. |
| `MAIL_FROM_NAME` | `BookStack` | Sender display name (rejects CR/LF header injection). |
| `MAIL_SENDMAIL_COMMAND` | `/usr/sbin/sendmail -bs` | Executed directly via argv without shell interpolation; shell metacharacters and control characters are rejected. |

## Editors, content filtering, CSP, and REST API

| Key | Default | Notes |
| --- | --- | --- |
| `DRAWIO` | `https://embed.diagrams.net/?embed=1&proto=json&spin=1&configure=1` (unless `DISABLE_EXTERNAL_SERVICES=true`) | Set to `false`/`0` to disable draw.io, `true`/`1` for the default embed URL, or a custom `http://`/`https://` embed URL without credentials. |
| `REVISION_LIMIT` | `100` | Maximum stored revisions per page before pruning (up to 10 excess rows pruned per version save). `0` makes all rows eligible; `false` or `(false)` disables pruning. |
| `APP_CONTENT_FILTERING` | enabled (`jhfa`) | Controls HTML sanitization (`laravel-rust-purifier`), CSP `script-src`/`object-src`, and revision-diff filtering. `false`, `(false)`, `0`, or empty disables page/entity write purification (preserving submitted page/entity HTML verbatim) and revision-diff filtering — comment writes always remain sanitized; letter flags control CSP (`j`) and revision-diff (`j`, `h`, `f`, `a`) filtering. |
| `ALLOW_CONTENT_SCRIPTS` | `false` | Legacy BookStack toggle checked only when `APP_CONTENT_FILTERING` is unset. `true`/`(true)`/`1` omits CSP `script-src`/`object-src` and disables revision-diff filtering; unrecognized values evaluate as `false`. |
| `ALLOWED_IFRAME_SOURCES` | `https://*.draw.io https://*.youtube.com https://*.youtube-nocookie.com https://*.vimeo.com` | Space-separated CSP `frame-src` allowlist (or `*`). Unsafe tokens and directive separators are dropped. |
| `ALLOWED_IFRAME_HOSTS` | unset | Space-separated CSP `frame-ancestors` host allowlist when embedding OxShelf inside external frames. Configuring external hosts omits `X-Frame-Options: SAMEORIGIN` on dynamic pages (OAuth consent pages always enforce `frame-ancestors 'none'` and `X-Frame-Options: DENY`). |
| `ALLOWED_IMAGE_SOURCES` | `http: https:` | Space-separated CSP `img-src` sources. |
| `ALLOWED_STYLE_SOURCES` | `unsafe-inline http: https:` | Space-separated CSP `style-src` sources (per-request nonce is added when `unsafe-inline` is absent). |
| `ALLOWED_DEFAULT_SOURCES` | unset | Optional CSP `default-src` fallback list (`'self'`, `'none'`, `data:`, `blob:`, or host sources). |
| `API_DEFAULT_ITEM_COUNT` | `100` | Default `count` returned by `ListingResponseBuilder` (minimum `1`). |
| `API_MAX_ITEM_COUNT` | `500` | Upper clamp on `count` for REST API listings (minimum `1`). |
| `API_REQUESTS_PER_MIN` | `180` | Per-authenticated-user sliding-window REST API rate limit (`0` denies all requests with `429`). |
| `ALLOWED_SSR_HOSTS` | `*` | Space-separated BookStack host allowlist for outbound webhooks, avatars, PDF external fetches, and remote module installs. |
| `OXSHELF_ALLOW_INTERNAL_SSR` | `false` | Opt-in allowing outbound `SsrUrlValidator` requests to private, loopback, link-local, or CGNAT addresses. Off by default. |

## Exports and PDF rendering

| Key | Default | Notes |
| --- | --- | --- |
| `EXPORT_PAGE_SIZE` | `a4` | PDF paper size. Only the exact value `letter` switches to US Letter; anything else uses ISO A4. |
| `EXPORT_PDF_COMMAND` | unset | Optional external PDF generator argv template using `{input_html_path}` and `{output_pdf_path}`. Split on ASCII whitespace without shell evaluation; quoting and shell metacharacters (`;`, `&`, `|`, `<`, `>`, `` ` ``, `$`, `(`, `)`, `'`, `"`, `\`) fail with `ConfigError::Invalid("EXPORT_PDF_COMMAND")`. |
| `EXPORT_PDF_COMMAND_TIMEOUT` | `15` | Positive whole-second timeout for `EXPORT_PDF_COMMAND`. |
| `WKHTMLTOPDF` | unset | Path to `wkhtmltopdf` binary (a file named `wkhtmltopdf` in `OXSHELF_DATA_DIR` takes precedence over the env var). Used only when `ALLOW_UNTRUSTED_SERVER_FETCHING=true` and `EXPORT_PDF_COMMAND` is unset. |
| `ALLOW_UNTRUSTED_SERVER_FETCHING` | `false` | Allows PDF exports to fetch remote `http://`/`https://` assets through DNS-pinned `SsrUrlValidator` (and enables `WKHTMLTOPDF`). When `false`, remote URLs are blocked and unresolved asset references are stripped before invoking `EXPORT_PDF_COMMAND`. |

## Themes

| Key | Default | Notes |
| --- | --- | --- |
| `APP_THEME` | unset | Single directory segment matching `[A-Za-z0-9_-]+` under `<OXSHELF_DATA_DIR>/themes/<APP_THEME>/`. Path separators or `..` fail with `ConfigError::Invalid("APP_THEME")`. |

## Authentication, MFA, and enterprise SSO

OxShelf wires MFA and enterprise SSO through the companion crates [laravel-rust-google2fa](https://oss.bowerbird.si/google2fa/), [laravel-rust-oidc](https://oss.bowerbird.si/oidc/), [laravel-rust-socialite-providers](https://oss.bowerbird.si/socialite-providers/), [laravel-rust-ldap](https://oss.bowerbird.si/ldap/), and [laravel-rust-saml2](https://oss.bowerbird.si/saml2/). See the [Cookbook](cookbook.md) for complete copy-paste OIDC, LDAPv3, and SAML 2.0 `.env` blocks.

| Key | Default | Notes |
| --- | --- | --- |
| `AUTH_METHOD` | `standard` | Primary login guard: `standard`, `ldap`, `saml2`, or `oidc`. Unknown values fail with `ConfigError::Invalid("AUTH_METHOD")`. |
| `AUTH_AUTO_INITIATE` | `false` | Automatically submits the OIDC or SAML2 login form on `GET /login` when no Socialite driver is active and `?prevent_auto_init=true` is absent. With `GITHUB_LOGIN_ONLY=true`, `GET /login` redirects to GitHub instead, unless an error is shown or `?prevent_auto_init=true` is present. |

### OIDC

| Key | Default | Notes |
| --- | --- | --- |
| `OIDC_NAME` | `SSO` | Button label on the login form. |
| `OIDC_CLIENT_ID` | unset | Relying-party client identifier. |
| `OIDC_CLIENT_SECRET` | unset | Relying-party secret (used with HTTP Basic token exchange; redacted in `Debug`). |
| `OIDC_ISSUER` | unset | Issuer URL; must use `https://`. |
| `OIDC_ISSUER_DISCOVER` | `false` | Fetches `<issuer>/.well-known/openid-configuration` (HTTPS only, no redirects, 5 s timeout, 15-minute cache). |
| `OIDC_PUBLIC_KEY` | unset | Local PEM key URI using `file://<path>`. |
| `OIDC_AUTH_ENDPOINT` / `OIDC_TOKEN_ENDPOINT` / `OIDC_USERINFO_ENDPOINT` | unset | Explicit `https://` endpoint URLs when discovery is disabled. |
| `OIDC_END_SESSION_ENDPOINT` | `false` | `false` disables RP-initiated logout; `true` uses discovered endpoint; an `https://` URL forces a specific logout URL. |
| `OIDC_DISPLAY_NAME_CLAIMS` | `name` | `|`-separated claim list joined for user display names. |
| `OIDC_EXTERNAL_ID_CLAIM` | `sub` | Claim mapped to exact-byte `users.external_auth_id`. |
| `OIDC_ADDITIONAL_SCOPES` | empty | Comma-separated scopes appended to `openid profile email`. |
| `OIDC_ALLOWED_ALGS` | `RS256` | OxShelf hardening setting. Comma-separated allowlist from `RS256`, `RS384`, `RS512`, `PS256`, `PS384`, `PS512`, `ES256`, `ES384`. `none` and `HS*` are rejected. |
| `OIDC_FETCH_AVATAR` | `false` | Fetches the `picture` claim through `SsrUrlValidator` and `laravel-rust-image`. |
| `OIDC_USER_TO_GROUPS` | `false` | Enables `GroupSyncService` role mapping on login. |
| `OIDC_GROUPS_CLAIM` | `groups` | Dot-path to the group array claim (for example `realm_access.roles`). |
| `OIDC_REMOVE_FROM_GROUPS` | `false` | Replaces non-matched roles on login (always re-attaching the default registration role). |
| `OIDC_DUMP_USER_DETAILS` | `false` | Debug-only. Returns validated claims JSON with `no-store` instead of signing in. Logs a startup warning. |

### Socialite (10 built-in drivers)

Supported driver prefixes `<P>`: `GOOGLE`, `GITHUB`, `FACEBOOK`, `SLACK`, `TWITTER`, `AZURE`, `OKTA`, `GITLAB`, `TWITCH`, `DISCORD`. A driver activates when `<P>_APP_ID`, `<P>_APP_SECRET`, and `APP_URL` are all set. The callback URI is fixed to `<APP_URL>/login/service/<driver>/callback`.

| Key | Default | Notes |
| --- | --- | --- |
| `<P>_APP_ID` / `<P>_APP_SECRET` | unset | OAuth client ID and secret (`TWITTER` uses OAuth 1.0a; all others use OAuth 2.0 with PKCE S256 where supported). |
| `<P>_AUTO_REGISTER` | `false` | Registers unknown users on callback even when `registration-enabled` is off. |
| `<P>_AUTO_CONFIRM_EMAIL` | `false` | Auto-confirms only emails marked verified by the provider. |
| `GOOGLE_SELECT_ACCOUNT` | `false` | Adds `prompt=select_account` to Google requests. |
| `AZURE_TENANT` | unset | Microsoft Entra ID / Azure AD tenant identifier. |
| `OKTA_BASE_URL` | unset | Organization base URL (`http://` or `https://`). |
| `GITLAB_BASE_URI` | unset | Self-hosted GitLab base URI (`http://` or `https://`). |
| `GITHUB_ALLOWED_ORGS` | unset | OxShelf's own setting. Up to 10 comma-separated `<name>:<id>` pairs of GitHub organizations; a GitHub sign-in then needs an active membership in one of them, checked at every sign-in. Adds the `read:org` scope. Set but empty, invalid, or set without GitHub sign-in fails startup. See [GitHub sign-in for an organization](github-sign-in.md). |
| `GITHUB_LOGIN_ONLY` | `false` | OxShelf's own setting. GitHub is the only sign-in: the password form, password reset, registration and invitations are closed. Needs `AUTH_METHOD=standard`, GitHub sign-in, no other Socialite driver, and `APP_KEY`. |
| `GITHUB_ORG_RECHECK_MINUTES` | `480` | OxShelf's own setting. With `GITHUB_ALLOWED_ORGS`, a session ends this many minutes after its membership check. Integer from 5 to 10080. |

### LDAP

| Key | Default | Notes |
| --- | --- | --- |
| `LDAP_SERVER` | unset | Server URI (`ldaps://host:636`, `ldap://host:389`, or bare `host[:port]` normalized to `ldap://`). |
| `LDAP_START_TLS` | `true` on `ldap://`, `false` on `ldaps://` | Encrypted LDAP transport is mandatory: setting `LDAP_START_TLS=false` on `ldap://` or `LDAP_START_TLS=true` on `ldaps://` when `AUTH_METHOD=ldap` fails with `ConfigError::Invalid("LDAP_START_TLS")`. |
| `LDAP_TLS_CA_CERT` | unset | Path to a custom CA PEM file or certificate directory. |
| `LDAP_TLS_INSECURE` | `false` | Disables LDAP TLS certificate verification; logs a startup warning when enabled. |
| `LDAP_DN` / `LDAP_PASS` | unset | Bind DN and password for the system search account (anonymous bind when both are unset). |
| `LDAP_BASE_DN` | unset | Search base DN for user lookups. |
| `LDAP_USER_FILTER` | `(&(uid={user}))` | Filter template (`{user}` and `${user}` are full-byte hex-escaped per RFC 4515). |
| `LDAP_VERSION` | `3` (effective default when unset) | OxShelf is **LDAPv3-only**. Leave unset or set to `3`; setting `LDAP_VERSION=2` is rejected when establishing an LDAP connection. |
| `LDAP_ID_ATTRIBUTE` | `uid` | Attribute mapped to `users.external_auth_id` (prefix with `BIN;` for binary attributes such as `BIN;objectGUID`). |
| `LDAP_EMAIL_ATTRIBUTE` | `mail` | Email attribute name. |
| `LDAP_DISPLAY_NAME_ATTRIBUTE` | `cn` | `|`-separated attribute list joined for display names. |
| `LDAP_FOLLOW_REFERRALS` | `false` | Parsed for BookStack configuration compatibility; the underlying LDAP transport rejects cross-server referrals as errors rather than following them automatically. |
| `LDAP_USER_TO_GROUPS` | `false` | Enables `GroupSyncService` from recursive group DNs (capped at 32 levels and 1024 groups). |
| `LDAP_GROUP_ATTRIBUTE` | `memberOf` | Attribute containing group DNs. |
| `LDAP_REMOVE_FROM_GROUPS` | `false` | Detaches unmatched roles on login. |
| `LDAP_THUMBNAIL_ATTRIBUTE` | unset | Binary avatar attribute (for example `thumbnailPhoto`), capped at 1 MiB. |
| `LDAP_DUMP_USER_DETAILS` / `LDAP_DUMP_USER_GROUPS` | `false` | Debug-only JSON dumps; both emit startup warnings when enabled. |

### SAML 2.0

| Key | Default | Notes |
| --- | --- | --- |
| `SAML2_NAME` | `SSO` | Button label on the login form. |
| `SAML2_IDP_ENTITYID` | unset | IdP entity ID (must be an `https://` metadata URL when `SAML2_AUTOLOAD_METADATA=true`). |
| `SAML2_AUTOLOAD_METADATA` | `false` | Fetches IdP metadata over HTTPS via DNS-pinned `SsrUrlValidator`. |
| `SAML2_IDP_SSO` / `SAML2_IDP_SLO` | unset | IdP single sign-on and single logout URLs. |
| `SAML2_IDP_x509` | unset | IdP X.509 signing certificate. |
| `SAML2_IDP_AUTHNCONTEXT` | `true` | `true` requests `PasswordProtectedTransport`; `false` omits `RequestedAuthnContext`; space-separated URIs send explicit contexts. |
| `SAML2_SP_x509` / `SAML2_SP_x509_KEY` | unset | SP signing certificate and private key (enables AuthnRequest and SLO signing by default). |
| `SAML2_EMAIL_ATTRIBUTE` | `email` | Assertion attribute for user email (falls back to `NameID` when valid). |
| `SAML2_DISPLAY_NAME_ATTRIBUTES` | `username` | `|`-separated attribute list joined for display names. |
| `SAML2_EXTERNAL_ID_ATTRIBUTE` | unset | Optional attribute for `external_auth_id` (defaults to `NameID`). |
| `SAML2_USER_TO_GROUPS` | `false` | Enables `GroupSyncService` on SAML login. |
| `SAML2_GROUP_ATTRIBUTE` | `group` | Array-valued assertion attribute containing group names. |
| `SAML2_REMOVE_FROM_GROUPS` | `false` | Detaches unmatched roles on login. |
| `SAML2_ONELOGIN_OVERRIDES` | unset | JSON allowlist (`strict`, `debug`, `baseurl`, `sp`, `idp`, `security`). Unknown keys, `strict: false`, `security.wantXMLValidation: false`, `security.wantNameId: false`, encrypted assertion/NameID flags (`wantAssertionsEncrypted`, `nameIdEncrypted`, `wantNameIdEncrypted`), and fingerprint-only certs are rejected (config parse fails with `ConfigError::Invalid("SAML2_ONELOGIN_OVERRIDES")` or SAML client setup fails closed). |
| `SAML2_DUMP_USER_DETAILS` | `false` | Debug-only dump after XML signature validation; logs a startup warning. |

## MCP OAuth 2.1 server

| Key | Default | Notes |
| --- | --- | --- |
| `MCP_ENABLED` | `true` | Enables `/mcp`, `/oauth/*`, and `/.well-known/oauth-*` discovery. Outside `local` and `testing`, requires `APP_URL` to use `https://`. |
| `MCP_OAUTH_DCR` | `true` | Enables RFC 7591 Dynamic Client Registration (`POST /oauth/register`). |
| `MCP_OAUTH_CIMD` | `true` | Enables HTTPS port-443 Client Identifier Metadata Document fetching. |
| `MCP_OAUTH_ACCESS_TTL` | `3600` | Access token lifetime in seconds. |
| `MCP_OAUTH_REFRESH_DAYS` | `180` | Refresh token lifetime in days. |
| `MCP_OAUTH_REFRESH_GRACE` | `120` | Grace window in seconds for retrying a rotated refresh token before replay revocation triggers. |
| `MCP_OAUTH_CODE_TTL` | `300` | Single-use authorization code lifetime in seconds. |
| `MCP_OAUTH_PENDING_TTL` | `1800` | Pending browser approval lifetime in seconds. |
| `MCP_OAUTH_METADATA_CACHE_HOURS` | `24` | CIMD document cache lifetime in hours. |
| `MCP_OAUTH_METADATA_MAX_STALE_HOURS` | `168` | Maximum stale CIMD age in hours during upstream outages. |
| `MCP_OAUTH_RETENTION_DAYS` | `90` | Retention window in days before expired/revoked OAuth records are pruned. |
| `MCP_OAUTH_TOKEN_PREFIX` | `oxshelf_` | Prefix on generated OAuth tokens (1–64 ASCII alphanumeric, `_`, or `-`). |
| `MCP_OAUTH_CLIENT_ID_PREFIX` | `oxshelf_c_` | Prefix on dynamic client IDs (1–64 ASCII alphanumeric, `_`, or `-`). |
| `MCP_OAUTH_AUTHORIZATIONS_PER_HOUR` | `60` | Per-IP `/oauth/authorize` rate limit. |
| `MCP_OAUTH_REGISTRATIONS_PER_HOUR` | `30` | Per-IP `/oauth/register` rate limit. |
| `MCP_OAUTH_TOKENS_PER_MINUTE` | `60` | Per-IP `/oauth/token` rate limit. |
| `MCP_OAUTH_APPROVALS_PER_HOUR` | `10` | Per-user `/oauth/approve/{id}` decision rate limit. |
| `MCP_ALLOWED_ORIGINS` | empty | Comma-separated canonical browser origins (`https://host[:port]`, no path, query, fragment, trailing slash, or `*`) allowed to call `/mcp` in addition to `APP_URL`'s own origin. |

## Hybrid search and embeddings

Semantic embeddings are **disabled by default** (`EMBEDDINGS_PROVIDER=none`) with zero outbound network requests. Settings in this section enforce a dedicated egress policy and never widen BookStack's webhook `ALLOWED_SSR_HOSTS` or `OXSHELF_ALLOW_INTERNAL_SSR` rules. See [Hybrid search and near-duplicates](hybrid-search.md) for Ollama and `pgvector` guides.

| Key | Default | Notes |
| --- | --- | --- |
| `EMBEDDINGS_PROVIDER` | `none` | Accepts `none` (`false`/`off`), `openai_compatible` (`openai-compatible`), or `ollama`. Any other value returns `ConfigError::Invalid("EMBEDDINGS_PROVIDER")`. |
| `EMBEDDINGS_ENDPOINT` | unset | Required when `EMBEDDINGS_PROVIDER` is enabled. Must be `https://` unless `EMBEDDINGS_ALLOW_INSECURE_HTTP=true`; rejects userinfo, fragments, and control characters. Outbound calls never follow redirects. |
| `EMBEDDINGS_MODEL` | unset | Required when enabled (1–128 UTF-8 bytes, no control characters). |
| `EMBEDDINGS_API_KEY` | unset | Optional Bearer token held in a zeroizing wrapper, redacted in `Debug`, and sent strictly to `EMBEDDINGS_ENDPOINT`'s origin. |
| `EMBEDDINGS_DIMENSIONS` | provider default | Optional positive integer `1..=4096` (`0` or unset uses the model's native dimension). |
| `EMBEDDINGS_ALLOW_INTERNAL` | `false` | Startup-validated boolean permitting loopback, private, link-local, or CGNAT IPs for `EMBEDDINGS_ENDPOINT` only (for local Ollama or private clusters). |
| `EMBEDDINGS_ALLOW_INSECURE_HTTP` | `false` | Startup-validated boolean permitting plain `http://` for `EMBEDDINGS_ENDPOINT` (intended for loopback or private tunnels). |
| `EMBEDDINGS_TIMEOUT_SECS` | `15` | Per-request timeout in seconds (`1..=120`). |
| `EMBEDDINGS_MIN_SIMILARITY` | `0.25` | Minimum cosine similarity threshold (`0.0..=1.0`) for semantic matches. |

## OpenTelemetry

OpenTelemetry trace export is built in via `laravel-rust` (`reqwest` + `rustls`, no OpenSSL) and **disabled by default** (zero outbound network traffic) until an OTLP endpoint is configured.

| Key | Default | Notes |
| --- | --- | --- |
| `OTEL_SDK_DISABLED` | `false` | Set `true` to disable export even when an endpoint is configured. |
| `OTEL_TRACES_EXPORTER` | `otlp` | Accepts `otlp` or `none` (case-insensitive). Any other value fails with `ConfigError::Invalid("OTEL_TRACES_EXPORTER")`. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | Base OTLP/HTTP collector URL (`http://` or `https://`, no userinfo, query, fragment, backslash, or whitespace). OxShelf appends `/v1/traces` automatically. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | unset | Full trace-specific collector URL; takes precedence over `OTEL_EXPORTER_OTLP_ENDPOINT` without appending `/v1/traces`. |
| `OTEL_EXPORTER_OTLP_HEADERS` | unset | Comma-separated `name=percent_encoded_value` collector headers (redacted in `Debug` and scrubbed from `OxShelfConfig::get`). |
| `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | unset | Trace-specific headers merged case-insensitively over `OTEL_EXPORTER_OTLP_HEADERS` (also redacted and scrubbed). |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | `10000` | OTLP HTTP export timeout in milliseconds (positive integer; defaults to 10 s). |
| `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT` | `OTEL_EXPORTER_OTLP_TIMEOUT` | Trace-specific export timeout in milliseconds; takes precedence over `OTEL_EXPORTER_OTLP_TIMEOUT`. |
| `OTEL_SERVICE_NAME` | see precedence below | Service resource name. |
| `OTEL_RESOURCE_ATTRIBUTES` | empty | Comma-separated `key=percent_encoded_value` resource attributes. |
| `OTEL_TRACES_SAMPLER` | `parentbased_always_on` | Accepts `always_on`, `always_off`, `traceidratio`, `parentbased_always_on`, `parentbased_always_off`, or `parentbased_traceidratio`. |
| `OTEL_TRACES_SAMPLER_ARG` | `1.0` | Finite float in `0.0..=1.0` for ratio-based samplers. |

**Service-name precedence:** `OTEL_SERVICE_NAME` → `service.name` in `OTEL_RESOURCE_ATTRIBUTES` → `APP_NAME` → `"oxshelf"`.

**Header redaction and redirect safety:** `OTEL_EXPORTER_OTLP_HEADERS` and `OTEL_EXPORTER_OTLP_TRACES_HEADERS` are stored in `Zeroizing<String>` buffers, removed from the raw key-value map so `OxShelfConfig::get` returns `None`, and formatted as `[REDACTED]` in `Debug`. The OTLP HTTP exporter configures `reqwest::redirect::Policy::none()` so `307`/`308` redirects cannot leak collector credentials or span payloads to another host.

## How `ConfigError` behaves

`OxShelfConfig::load` and `OxShelfConfig::from_pairs` fail fast before opening database pools or binding sockets. Every error variant intentionally omits the untrusted value:

| Variant | Trigger | Recovery |
| --- | --- | --- |
| `ConfigError::Dotenv` | `<data_dir>/.env` exists but cannot be read or parsed | Check file permissions and `.env` quoting/escape syntax. |
| `ConfigError::DatabaseDriver` | `DB_CONNECTION` is set to something other than `mysql`, `mariadb`, `pgsql`, `postgres`, `postgresql`, or `sqlite` | Set `DB_CONNECTION` to `pgsql`, `sqlite`, `mysql`, or `mariadb`. |
| `ConfigError::Prefix(InvalidPrefix)` | `DB_TABLE_PREFIX` contains non-`[A-Za-z0-9_]` characters or exceeds the 64-byte identifier budget | Restrict `DB_TABLE_PREFIX` to short ASCII alphanumeric/underscore identifiers. |
| `ConfigError::Invalid(&'static str)` | The named key failed validation (for example `APP_URL`, `APP_URL mount path`, `APP_URL (MCP requires HTTPS)`, `APP_KEY`, `LDAP_START_TLS`, `OTEL_TRACES_SAMPLER`) | Fix the named environment variable using the rules above. |
