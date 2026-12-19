# Troubleshooting

Diagnose and fix real OxShelf startup errors, database and collation mismatches, MFA and SSO warnings, storage checks, OTLP issues, and theme blockers.

## Quick error reference

| Error or symptom | Likely cause | Fix |
| --- | --- | --- |
| `ConfigError::Invalid("APP_URL")` / `APP_URL mount path` | Missing scheme, credentials, query, fragment, `//`, or `.`/`..` in `APP_URL` | Set a clean canonical `https://host[/subpath]` |
| `ConfigError::Invalid("APP_URL (MCP requires HTTPS)")` | `APP_ENV` defaults to `production` and `MCP_ENABLED=true` requires HTTPS | Set `APP_ENV=local` locally, `https://` in production, or `MCP_ENABLED=false` |
| `ConfigError::DatabaseDriver` | `DB_CONNECTION` is unrecognized | Set `DB_CONNECTION` to `pgsql`, `sqlite`, `mysql`, or `mariadb` |
| `ConfigError::Invalid("EMBEDDINGS_*")` | Embeddings enabled without HTTPS endpoint, model, or internal opt-in | Set `EMBEDDINGS_ENDPOINT` + `EMBEDDINGS_MODEL`, and opt in with `EMBEDDINGS_ALLOW_INTERNAL=true` / `EMBEDDINGS_ALLOW_INSECURE_HTTP=true` for local Ollama |
| `MigrationError::Incompatible` | DB engine version, binary collation, prefix, or v26.09.3 ledger mismatch | Run `oxshelf oxshelf:migrate-from-bookstack --dry-run --json` |
| `MigrationError::Locked` | Another process holds the migration advisory lock | Run `oxshelf migrate` once before starting replicas |
| `target has an interrupted import` | A previous `oxshelf migrate-db` copy died mid-run | Run `oxshelf migrate-db --to=<url> --abort-cleanup` before retrying |
| `ConfigError::Invalid("LDAP_START_TLS")` | Unencrypted `ldap://` (`false`) or `StartTLS` on `ldaps://` (`true`) | Leave `LDAP_START_TLS` unset (or `true` for `ldap://`, `false` for `ldaps://`) |
| `ConfigError::Invalid("GITHUB_ALLOWED_ORGS")` | An entry isn't `<name>:<id>`, a name or ID is malformed, the list is empty, or it has more than 10 entries | Write each organization as `name:id`, comma-separated; see [GitHub sign-in](github-sign-in.md#configure-oxshelf) |
| `invalid GITHUB_LOGIN_ONLY` / `invalid GITHUB_LOGIN_ONLY (requires …)` / `invalid GITHUB_ALLOWED_ORGS (requires the GitHub driver)` | `GITHUB_LOGIN_ONLY` isn't one of `true`, `false`, `1`, `0`, `(true)` or `(false)` (any case), or GitHub-only mode or an organization list lacks the setup it needs | Set what the message names: `AUTH_METHOD=standard`, `APP_KEY`, the GitHub app keys, and no other social driver. A malformed `APP_KEY` reports `invalid APP_KEY` on its own |
| GitHub-only mode refuses BookStack's default credentials | A migrated BookStack database still has its seeded administrator with the default password | Run `oxshelf bookstack:create-admin --initial`, or delete that account |
| `mfa_values` warning / `unreadable_rows > 0` | `APP_KEY` missing or differs from BookStack's `APP_KEY` | Copy BookStack's exact `APP_KEY`, or reset affected users with `bookstack:reset-mfa` |
| `ApiAuthError::CookieGetOnly` (`403`) | Session cookie sent alongside `Authorization: Token` on a non-`GET` `/api/*` call | Drop session cookies from API token requests |
| `theme-migrate --preflight` exits `1` | `.blade.php`, `functions.php`, PHP lang files, symlinks, or invalid manifest | Convert views to `.blade.html`, JSON catalogs, and `oxshelf-theme.json` |
| `oxshelf --healthcheck` exits `1` | Non-loopback `OXSHELF_LISTEN`, server down, or `/status` check failed | Bind `127.0.0.1` or `0.0.0.0`, match `OXSHELF_DATA_DIR`, and inspect `<mount>/status` |

## `ConfigError::Invalid("APP_URL")` or `APP_URL mount path`

- **Symptom:** Startup aborts with `invalid APP_URL` or `invalid APP_URL mount path`.
- **Cause:** `APP_URL` is missing a canonical `http://` or `https://` scheme, embeds credentials, contains whitespace, control characters, `?`, `#`, `\`, `%`, `//`, or `.` / `..` segments, or uses path characters outside ASCII `[A-Za-z0-9/._~-]`.
- **Fix:** Set `APP_URL` to a canonical origin and optional clean subpath such as `https://wiki.example.test` or `https://wiki.example.test/kb`.

## `ConfigError::Invalid("APP_URL (MCP requires HTTPS)")`

- **Symptom:** Startup fails with `invalid APP_URL (MCP requires HTTPS)` even though `APP_URL=http://127.0.0.1:8080` looks valid.
- **Cause:** `APP_ENV` defaults to `production` when unset or blank, and `MCP_ENABLED` defaults to `true`. Outside `local` and `testing`, MCP OAuth 2.1 requires an `https://` `APP_URL`.
- **Fix:** For local development, set `APP_ENV=local` in `.env`. For production behind TLS termination, set `APP_URL=https://wiki.example.test`. If you want HTTP without MCP in an isolated environment, set `MCP_ENABLED=false`.

## `ConfigError::DatabaseDriver` (`unsupported DB_CONNECTION`)

- **Symptom:** Startup fails with `unsupported DB_CONNECTION: expected mysql, mariadb, pgsql, postgres, postgresql, or sqlite`.
- **Cause:** `DB_CONNECTION` is set to an unsupported driver name.
- **Fix:** Set `DB_CONNECTION` to `pgsql` (or `postgres` / `postgresql`), `sqlite`, `mysql`, or `mariadb`. See [Multi-database engines and `migrate-db`](multi-database.md).

## `ConfigError::Invalid("EMBEDDINGS_*")` or local Ollama blocked

- **Symptom:** Startup fails with `invalid EMBEDDINGS_ENDPOINT` / `invalid EMBEDDINGS_MODEL`, or `oxshelf search:reindex-embeddings` fails at runtime when connecting to `http://127.0.0.1:11434/api/embed`.
- **Cause:** When `EMBEDDINGS_PROVIDER` is enabled (`openai_compatible` or `ollama`), startup requires `EMBEDDINGS_ENDPOINT` and `EMBEDDINGS_MODEL` and enforces `https://` unless `EMBEDDINGS_ALLOW_INSECURE_HTTP=true`. At request time, outbound calls block private/loopback IPs unless `EMBEDDINGS_ALLOW_INTERNAL=true` and never follow redirects.
- **Fix:** For local Ollama, explicitly set `EMBEDDINGS_ALLOW_INTERNAL=true` and `EMBEDDINGS_ALLOW_INSECURE_HTTP=true` alongside `EMBEDDINGS_ENDPOINT=http://127.0.0.1:11434/api/embed` and `EMBEDDINGS_MODEL=<model>`. Keep `ALLOWED_SSR_HOSTS` scoped to webhooks only — embeddings use their own egress settings.

## Signed webhook fails delivery with secret or redirect error

- **Symptom:** The delivery inspector at `/settings/webhooks/{id}` shows a terminal `failed` attempt mentioning `APP_KEY`, secret decryption, or redirects.
- **Cause:** Signed webhooks fail closed when `APP_KEY` is missing or changed without replacing encrypted secrets (any non-NULL primary or previous ciphertext that cannot be decrypted with the current `APP_KEY` aborts delivery, even after rotation overlap expires), or when the webhook endpoint responds with a cross-origin redirect or a `301`/`302`/`303` redirect (which would leak `X-OxShelf-Signature` or change `POST` to `GET`).
- **Fix:** Restore the original `APP_KEY`, or click **Generate secret** on `/settings/webhooks/{id}` (which replaces the primary secret and clears any undecryptable previous secret — note that **Rotate secret** alone retains the old ciphertext as `previous_secret_ciphertext` until you also click **Finalize rotation**). Point the webhook endpoint directly at its final canonical URL (same-origin `307`/`308` redirects are allowed; cross-origin redirects are blocked).

## `oxshelf migrate-db` reports `target has an interrupted import`

- **Symptom:** `oxshelf migrate-db` exits with `target has an interrupted import; run --abort-cleanup`.
- **Cause:** An earlier cutover run was terminated before verification completed, leaving the `oxshelf_cutover_in_progress_v1` ownership marker table in the target namespace.
- **Fix:** Run `oxshelf migrate-db --to="<target-url>" --to-prefix="<prefix>" --abort-cleanup` to drop only OxShelf tables belonging to the incomplete import, then re-run the copy command.

## Incompatible database version, collation, ledger, or `DB_TABLE_PREFIX`

- **Symptom:** `oxshelf migrate` fails with `MigrationError::Incompatible`, or `oxshelf:migrate-from-bookstack --apply` fails with `BookStack baseline does not match: verify engine version (MySQL 8.0+ or MariaDB 10.6+), MCP binary collation, table prefix, migration ledger and users.external_auth_id collation`, or startup rejects `DB_TABLE_PREFIX`.
- **Cause:** One of five prerequisites failed:
  1. The database server is older than MySQL 8.0 (needs `utf8mb4_0900_bin`) or MariaDB 10.6 (needs `utf8mb4_nopad_bin`).
  2. `DB_TABLE_PREFIX` does not match the existing tables, contains invalid characters, or makes `permission_role_permission_id_foreign` exceed 64 bytes.
  3. The BookStack database is not at `v26.09.3` (all 41 tables and all 103 rows in `migrations` must match).
  4. `users.external_auth_id` lost its `utf8mb4_bin` collation.
  5. A previous fresh install failed mid-DDL before seeding committed.
- **Fix:** Run `oxshelf oxshelf:migrate-from-bookstack --dry-run --json` to see which check returned `false`. Upgrade the DB engine or PHP BookStack to `v26.09.3`, verify `DB_TABLE_PREFIX`, restore `users.external_auth_id` to `utf8mb4_bin` (you can inspect the SQL from `oxshelf bookstack:db-utf8mb4`), or recreate an empty database if a fresh install was interrupted.

## `MigrationError::Locked`

- **Symptom:** `oxshelf migrate` or `oxshelf serve` exits with `timed out acquiring the OxShelf baseline lock`.
- **Cause:** Another OxShelf process holds the per-database/prefix MySQL advisory lock for more than 15 seconds during baseline or additive migrations.
- **Fix:** Wait for the other migration process to finish (never run concurrent migrations at startup across replicas; run `oxshelf migrate` once before rolling out app instances).

## Startup warning: `mfa_values` rows exist without `APP_KEY`

- **Symptom:** `oxshelf serve` prints `Warning: N mfa_values row(s) exist in the database, but APP_KEY is not configured; MFA enrollment and verification will fail closed until APP_KEY is set.`, or `oxshelf:migrate-from-bookstack --dry-run` reports `unreadable_rows > 0`.
- **Cause:** `APP_KEY` is missing or differs from the BookStack `APP_KEY` that encrypted existing `mfa_values` rows.
- **Fix:** Copy the exact `APP_KEY` (`base64:...` or 32-byte raw string) from BookStack's `.env` into OxShelf's `.env` or process environment and re-run `oxshelf:migrate-from-bookstack --dry-run` until `unreadable_rows` is `0`. If the original `APP_KEY` was lost, reset affected users with `oxshelf bookstack:reset-mfa --email=<address> -f` and have them re-enroll.

## Startup warnings for SSO debug dumps, `LDAP_TLS_INSECURE`, or SAML2 SHA-1

- **Symptom:** `oxshelf serve` prints warnings naming `OIDC_DUMP_USER_DETAILS`, `SAML2_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_GROUPS`, `LDAP_TLS_INSECURE`, or `SAML2_ONELOGIN_OVERRIDES` (`rejectDeprecatedAlgorithm=false`).
- **Cause:** A debug dump flag stops sign-in and returns JSON attribute dumps, `LDAP_TLS_INSECURE` disables TLS certificate checks, or `SAML2_ONELOGIN_OVERRIDES` requested SHA-1 (which OxShelf's SAML2 verifier still rejects).
- **Fix:** Set all `*_DUMP_*` flags and `LDAP_TLS_INSECURE` to `false` in production (use `LDAP_TLS_CA_CERT` instead of disabling verification), and configure your SAML2 IdP to sign assertions with SHA-256 or stronger.

## `ConfigError::Invalid("LDAP_START_TLS")`

- **Symptom:** Startup fails with `invalid LDAP_START_TLS` when `AUTH_METHOD=ldap`.
- **Cause:** OxShelf forbids unencrypted LDAP transport. Setting `LDAP_START_TLS=false` on an `ldap://` (or bare `host:port`) server, or setting `LDAP_START_TLS=true` on an `ldaps://` server, is rejected.
- **Fix:** For `ldap://` (port 389), leave `LDAP_START_TLS` unset or `true`. For `ldaps://` (port 636), leave `LDAP_START_TLS` unset or `false`.

## `local_secure_restricted` images return `404` or `restricted_directory_ready: false`

- **Symptom:** Images fail to load with `404` under `STORAGE_TYPE=local_secure_restricted` (or `STORAGE_IMAGE_TYPE=local_secure_restricted`), or `oxshelf:migrate-from-bookstack --dry-run` reports `restricted_directory_ready: false`.
- **Cause:** Either `storage/uploads/images` does not exist, contains a symlink in its path (rejected by Unix `O_NOFOLLOW`), lacks read/write permissions for the OxShelf service user, the signed-in user lacks `View` permission on the owning page/book/shelf (or the page is another user's draft), or the file has no matching row in `images`.
- **Fix:** Verify `OXSHELF_DATA_DIR/storage/uploads/images` is a real directory (no symlinks anywhere in the path) owned by the OxShelf user, confirm existing BookStack `storage/uploads/images` files were copied into `OXSHELF_DATA_DIR`, and check the actor's permissions on the owning entity.

## OTLP exporter config errors or missing traces on redirect

- **Symptom:** Startup fails with `invalid OTEL_EXPORTER_OTLP_ENDPOINT` / `OTEL_EXPORTER_OTLP_HEADERS` / `OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`, or traces never arrive at a collector behind an HTTP redirect.
- **Cause:** OTLP endpoints reject embedded credentials, `?`, `#`, `\`, whitespace, or non-HTTP(S) schemes; header values must be valid `name=percent_encoded_value` pairs; sampler ratio must be in `0.0..=1.0`. At runtime, the OTLP client uses `redirect::Policy::none()` and never follows `307`/`308` redirects.
- **Fix:** Point `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) directly at the collector's final non-redirecting URL, percent-encode commas or spaces in `OTEL_EXPORTER_OTLP_HEADERS`, and confirm `OTEL_SDK_DISABLED` is not `true` and `OTEL_TRACES_EXPORTER` is not `none`.

## `theme-migrate --preflight` blockers

- **Symptom:** `oxshelf theme-migrate --preflight` exits `1` and lists diagnostics with severity `action` or `error`.
- **Cause:** Active theme files use PHP-only features or invalid paths:
  - `php_hooks`: `functions.php` is never executed by OxShelf.
  - `legacy_blade` / `inline_php`: `.blade.php` templates or `@php` / `<?php` / `<?=` blocks cannot run in OxBlade.
  - `php_translation`: PHP `lang/*.php` arrays must be JSON catalogs.
  - `symlink`: Symlinks are blocked inside active themes.
  - `invalid_module` / `invalid_theme_manifest` / `invalid_theme_registry` / `invalid_blade`: Malformed `bookstack-module.json`, `oxshelf-theme.json`, or `.blade.html` syntax.
- **Fix:** Run `oxshelf theme-migrate --preflight --json` to inspect each file and code. Convert `.blade.php` views to `.blade.html`, replace `functions.php` with `oxshelf-theme.json` adjacent includes (`render_before` / `render_after`) and `view_blocks` (or Rust `ThemeViews`/`DomainHook`), convert PHP translation arrays to JSON, and replace symlinks with regular files.

## `oxshelf --healthcheck` exits `1`

- **Symptom:** Container healthchecks or manual `oxshelf --healthcheck` runs fail with `OXSHELF_LISTEN must be loopback or wildcard`, `/status probe timed out`, or `expected HTTP 200 from /status`.
- **Cause:** `OXSHELF_LISTEN` is bound to a non-loopback interface IP (rather than `127.0.0.1`, `[::1]`, `0.0.0.0`, or `[::]`), the server is not running on that port, or one of `database`, `cache`, or `session` in `GET <mount>/status` returned `false`.
- **Fix:** Bind `OXSHELF_LISTEN` to `127.0.0.1:8080` (systemd/host) or `0.0.0.0:8080` (container), ensure `OXSHELF_DATA_DIR` matches the running server so `--healthcheck` reads the same `APP_URL` mount path, and curl `<mount>/status` directly to see whether `database`, `cache`, or `session` reported `false`.

## REST API mutation returns `403` (`ApiAuthError::CookieGetOnly`)

- **Symptom:** A `POST`, `PUT`, or `DELETE` call to `/api/*` fails with HTTP `403` and `"Only GET requests are allowed when using the API with cookie-based authentication"` even though a valid `Authorization: Token <id>:<secret>` header was sent.
- **Cause:** The HTTP client also sent the browser session cookie (`SESSION_COOKIE_NAME`, default `oxshelf_session`). Session cookies take precedence over `Authorization` headers on `/api/*` and allow `GET` requests only.
- **Fix:** Omit the session cookie jar when making API token requests (for example, do not pass `-b` / browser cookies alongside `Authorization: Token ...`).

## Webhooks or avatar refreshes fail against internal hosts

- **Symptom:** A webhook shows an error in `webhooks.last_error` or `bookstack:refresh-avatar` fails to reach a private/intranet host.
- **Cause:** `SsrUrlValidator` blocks private, loopback, link-local, and CGNAT IP addresses by default even when `ALLOWED_SSR_HOSTS=*`.
- **Fix:** Add an explicit non-wildcard host or IP entry to `ALLOWED_SSR_HOSTS` (or opt in explicitly with `OXSHELF_ALLOW_INTERNAL_SSR=true` if your threat model permits internal server-side requests).

## GitHub sign-in startup errors

- **Symptom:** Startup fails with `invalid GITHUB_ALLOWED_ORGS`, `invalid GITHUB_ORG_RECHECK_MINUTES`, `invalid GITHUB_LOGIN_ONLY`, `invalid GITHUB_ALLOWED_ORGS (requires the GitHub driver)`, or `invalid GITHUB_LOGIN_ONLY (requires …)`.
- **Cause:** The organization list is malformed or empty, the re-check interval isn't a whole number from 5 to 10080, `GITHUB_LOGIN_ONLY` isn't one of `true`, `false`, `1`, `0`, `(true)` or `(false)` (any case), or GitHub-only mode lacks `AUTH_METHOD=standard`, `APP_KEY`, the GitHub driver, or has another social driver configured.
- **Fix:** Follow [GitHub sign-in](github-sign-in.md#configure-oxshelf). Each list entry is `<name>:<id>`; get the ID from `https://api.github.com/orgs/<name>`.

## GitHub-only mode refuses BookStack's default credentials

- **Symptom:** `oxshelf serve` exits naming `bookstack:create-admin --initial` while `GITHUB_LOGIN_ONLY=true`.
- **Cause:** A database migrated from BookStack still has BookStack's seeded administrator account with its well-known default password. The password is unusable in GitHub-only mode, but would work again if the mode were turned off.
- **Fix:** Run `oxshelf bookstack:create-admin --initial` to take the account over with your own details, or delete the account, then start OxShelf again.

## Next steps

- Look up every environment variable rule in [Configuration](configuration.md).
- Copy working SSO, S3, MCP, and theme setups from the [Cookbook](cookbook.md).
- Review the full BookStack cutover runbook in [Migrating from PHP](migrating-from-php.md).
