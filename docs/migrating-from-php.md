# Migrating from PHP

Migrate an existing BookStack v26.09.3 MySQL or MariaDB installation to OxShelf with preflight audits, cutover steps, rollback notes, and parity differences.

OxShelf targets BookStack **v26.09.3** (commit `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`) on MySQL 8.0+ or MariaDB 10.6+. If your BookStack instance runs an older release, upgrade PHP BookStack to `v26.09.3` first so all 41 tables and all 103 rows in the `migrations` ledger match before cutting over.

Never run PHP BookStack and OxShelf concurrently against the same database or upload volume. Rehearse the procedure against a cloned backup before touching production.

## Before cutover: backup checklist

Capture a complete, consistent backup of your PHP BookStack deployment so you can roll back cleanly if needed:

1. **Database snapshot:** Export the BookStack database with consistent transactions and full schema metadata (using your database account and database name):
   ```sh
   mysqldump --single-transaction --routines --triggers --hex-blob \
     -h 127.0.0.1 -u <db-user> -p <db-name> > bookstack-v26.09.3-backup.sql
   ```
2. **Uploads and storage:** Back up both `public/uploads/` and `storage/uploads/` (including `storage/uploads/images/` and `storage/uploads/files/`) plus any custom `storage/fonts/dompdf/` fonts.
3. **Configuration and secrets:** Back up `.env`, recording `APP_KEY`, `APP_URL`, `DB_TABLE_PREFIX`, `APP_TIMEZONE`, `STORAGE_TYPE`, `STORAGE_IMAGE_TYPE`, `STORAGE_ATTACHMENT_TYPE`, and any SSO or S3 settings.
4. **Themes:** Back up `themes/` if `APP_THEME` is set.

## Step 1: drain PHP BookStack traffic and queued jobs

Before running cutover writes:

1. Stop incoming web traffic to PHP BookStack (or switch the reverse proxy to a maintenance page).
2. Let any active BookStack queue workers finish processing pending webhook and notification entries in the `jobs` table, then stop the PHP workers and inspect `failed_jobs` for anything requiring manual retry.
3. Confirm your database version is MySQL 8.0+ (providing `utf8mb4_0900_bin`) or MariaDB 10.6+ (providing `utf8mb4_nopad_bin`).

## Step 2: stage your OxShelf data directory and `.env`

Create your OxShelf `OXSHELF_DATA_DIR` (for example `/srv/oxshelf`) and copy your deployment state into it:

- Copy `.env`, preserving the exact `APP_KEY`, `DB_TABLE_PREFIX`, `APP_TIMEZONE`, `APP_URL`, and storage settings from BookStack.
- Copy `public/uploads/`, `storage/uploads/`, and (if used) `themes/` and `storage/fonts/dompdf/`.
- Ensure `storage/framework/cache/data`, `storage/framework/sessions`, `storage/uploads/images`, and `storage/uploads/files` are regular directories owned by the OxShelf service account without symlinks in their paths.

Keep these key settings unchanged during cutover:

- **`DB_TABLE_PREFIX`:** Must match BookStack's existing prefix byte for byte. OxShelf validates the prefix before querying and applies it to all 41 BookStack tables and every additive `oxshelf_*` / `mcp_*` table.
- **`APP_TIMEZONE`:** Preserve BookStack's timezone so calendar dates and API token `expires_at <= today` checks evaluate against the same day boundary.
- **`APP_KEY`:** Preserve BookStack's exact `APP_KEY` (`base64:...` or raw 32 bytes) so existing `mfa_values` rows decrypt on first sign-in.

## Step 3: run the read-only preflight audit

Run `oxshelf:migrate-from-bookstack --dry-run` before modifying the database. It writes nothing and checks engine version, collations, baseline tables, migration ledger, `mfa_values` decryptability, pending additive migrations, `access-mcp` seed targets, storage readiness, and active theme compatibility:

```sh
export OXSHELF_DATA_DIR=/srv/oxshelf
oxshelf oxshelf:migrate-from-bookstack --dry-run
```

Use `--json` for machine-readable output or `--theme-path=<path>` to inspect a theme directory explicitly:

```sh
oxshelf oxshelf:migrate-from-bookstack --dry-run --json
```

Verify every check in the report:

- `baseline.compatible` is `true` (`41` of `41` tables, `103` of `103` migrations, `ledger_matches: true`, `external_auth_id_utf8mb4_bin: true`, `mcp_collation_available: true`).
- `mfa_values.unreadable_rows` is `0` and `all_legacy_decryptable` is `true` (if `legacy_rows > 0`, `app_key_configured` must be `true`).
- `storage.restricted_directory_ready` is `true` if you use `local_secure_restricted`.
- `theme_preflight.blockers` is `0` (if `APP_THEME` is set).

If you run a custom visual theme, inspect it directly with `theme-migrate --preflight`:

```sh
oxshelf theme-migrate --preflight
oxshelf theme-migrate --preflight themes/<theme-name> --json
```

The scanner reports `.blade.php` templates needing migration to `.blade.html`, PHP `functions.php` hooks, inline `@php` / `<?php` directives, PHP `lang/*.php` arrays, invalid `bookstack-module.json` or `oxshelf-theme.json` manifests, and symlinks without executing PHP or writing files.

## Step 4: apply the one-way cutover and rebuild indexes

Once the dry run reports a compatible baseline and zero unexpected warnings, run `--apply` (adding `--rebuild-indexes` to rebuild `joint_permissions`, `references`, and `search_terms` cleanly after migration):

```sh
oxshelf oxshelf:migrate-from-bookstack --apply --rebuild-indexes
```

What `--apply` does:

1. Verifies the baseline compatibility gate again; refuses to write anything if the database engine, binary collation, table count, migration ledger, or `users.external_auth_id` collation does not match.
2. Creates OxShelf's additive `{prefix}oxshelf_migrations` ledger and the OAuth 2.1 MCP tables (`mcp_*`), leaving BookStack's 41 tables and 103-row `migrations` ledger untouched.
3. **One-time `access-mcp` seeding:** Grants `access-mcp` once to every role that currently holds `access-api`, recording the seed batch in `{prefix}oxshelf_migrations`. Later revocations of `access-mcp` persist across restarts and upgrades.
4. When `--rebuild-indexes` is passed, runs `permissions`, `references`, and `search` rebuilds in sequence.

## Step 5: start OxShelf and verify

Start OxShelf and check `/status`:

```sh
oxshelf serve
curl --fail https://wiki.example.test/status
```

Note on browser sessions: OxShelf does not share PHP session cookies or PHP-serialized Laravel session state with BookStack. Existing visitors sign in once after cutover. Existing `$2y$` bcrypt passwords, API tokens, roles, permissions, pages, revisions, attachments, images, webhooks, watches, and SSO `external_auth_id` bindings continue working immediately.

## Legacy MFA migration (`mfa_values`)

BookStack stores TOTP secrets and backup codes in `mfa_values` as Laravel `Crypt::encrypt` AES-256-CBC envelopes wrapping PHP-serialized strings (`s:<len>:"<bytes>";`).

OxShelf handles legacy rows without PHP `unserialize`:

- On first sign-in or update, OxShelf verifies the Laravel envelope HMAC-SHA256 in constant time, decrypts with `APP_KEY`, parses strictly against the bounded `s:<byte length>:"<bytes>";` grammar (rejecting every object, array, or reference tag), and validates the Base32 TOTP secret or backup-code JSON array.
- After successful verification, OxShelf rewrites that user's row **one-way** to `oxshelf-mfa:v1:<base64url(nonce || ciphertext || tag)>` using AES-256-GCM under an HKDF-SHA256 subkey of `APP_KEY` with associated data `"<user_id>:<method>"` and TOTP replay step tracking (`last_step`).
- Legacy ciphertext is never written back. Once rewritten, PHP BookStack cannot read that row.

## Rolling back to PHP BookStack

Because cutover writes additive `oxshelf_migrations` / `mcp_*` tables, seeds `access-mcp`, and rewrites verified `mfa_values` rows to `oxshelf-mfa:v1:`, rollback is **restore from backup**:

1. Stop `oxshelf`.
2. Restore the pre-cutover `mysqldump` snapshot and `public/uploads/` + `storage/uploads/` backup.
3. Start PHP BookStack against the restored snapshot.

If you ever need to move a database back after new wiki edits without restoring the full snapshot, users whose `mfa_values` rows were rewritten to `oxshelf-mfa:v1:` must have MFA reset and re-enrolled in BookStack.

## PHP BookStack vs OxShelf differences

Every ability and parity test is tracked in [`parity.toml`](../parity.toml). The table below lists deliberate differences and tightened defaults compared with BookStack v26.09.3:

| Area | BookStack v26.09.3 (PHP) | OxShelf (Rust) | Operator action |
| --- | --- | --- | --- |
| Logical Theme System (`themes.logical_php_hooks`, `diverged`) | Executes PHP `functions.php` hooks and `.blade.php` / `@php` blocks | No PHP runtime. Supports Visual Theme System overrides (`.blade.html`, JSON catalogs, icons, `public/`, modules), `oxshelf-theme.json` adjacent views and `ViewBlock` declarations, and typed Rust `ThemeViews` / `DomainHook` hooks | Run `oxshelf theme-migrate --preflight`; convert `.blade.php` to `.blade.html`, PHP lang files to JSON, and `functions.php` hooks to `oxshelf-theme.json`, ViewBlocks, or Rust hooks. |
| Database engines | MySQL 8.0+ / MariaDB | MySQL 8.0+ (`utf8mb4_0900_bin`) or MariaDB 10.6+ (`utf8mb4_nopad_bin`) only in v1; PostgreSQL and SQLite deferred to v2 | Keep `DB_CONNECTION` set to `mysql` or `mariadb` on a supported server version. |
| Runtime assets | Served from checkout directories on disk | Embedded in the single `oxshelf` binary and staged into a private `0700` temp directory unless all assets exist in `OXSHELF_DATA_DIR` | Keep only `.env`, `storage/`, `public/uploads/`, and `themes/` in `OXSHELF_DATA_DIR`. |
| Browser sessions | PHP file/database/Redis sessions | `SESSION_DRIVER=file` (and `CACHE_DRIVER=file` or `array`), incompatible with live PHP session files | Expect users to sign in once after cutover. |
| `mfa_values` encryption and replay | Laravel AES-256-CBC + PHP `unserialize`; no TOTP step replay guard | Verifies legacy rows without `unserialize`, rewrites one-way to AES-256-GCM `oxshelf-mfa:v1:`, enforces strictly increasing TOTP `last_step`, and deduplicates backup codes transactionally | Keep `APP_KEY` unchanged across cutover; back up before cutover for rollback. |
| LDAP transport | Allows unencrypted `ldap://` | Encrypted transport is mandatory: `ldap://` defaults to `LDAP_START_TLS=true` and rejects `LDAP_START_TLS=false`; `ldaps://` uses implicit TLS via `rustls` | Enable StartTLS on `ldap://` or use `ldaps://` with `LDAP_TLS_CA_CERT` if using an internal CA. |
| OIDC validation | Broad JWT defaults; dumps before validation; no nonce | `OIDC_ALLOWED_ALGS` defaults to `RS256` (`none` and `HS*` rejected), adds session-bound nonce, enforces HTTPS on `jwks_uri`, and dumps claims only after validation | Set `OIDC_ALLOWED_ALGS` if your IdP signs ID tokens with `RS384`/`RS512`/`PS*`/`ES256`/`ES384`. |
| SAML2 overrides & SHA-1 | Arbitrary PHP OneLogin array overrides | Typed allowlist for `SAML2_ONELOGIN_OVERRIDES`; rejects `strict: false`, `wantXMLValidation: false`, fingerprint-only certs, and SHA-1 signatures | Use full X.509 certificates and SHA-256+ signatures; keep strict XML validation enabled. |
| Socialite auto-confirm | Trusts unverified provider emails | `<P>_AUTO_CONFIRM_EMAIL` confirms only provider-verified emails; `registration-restrict` requires a verified email | Ensure your OAuth provider returns an email-verified signal when enabling auto-confirm. |
| Boolean env parsing | Mixed PHP truthiness (`=== true`, `!== false`) | Strict parser (`true`/`(true)`/`1` and `false`/`(false)`/`0`); other strings return `ConfigError::Invalid` | Use explicit `true` or `false` values in `.env`. |
| REST API token header | PHP `explode` tolerates extra colons | `Authorization: Token <token_id>:<secret>` rejects extra colons as malformed (`401`) | Send exact `<token_id>:<secret>` headers. |
| Outbound SSRF & OTLP | Host pattern checks only; no DNS socket pinning | DNS-pinned `SsrUrlValidator` blocks private/loopback/link-local/CGNAT IPs on webhooks, avatars, PDF external fetches, and module installs; OTLP exporter disables redirects | Opt in to internal webhook targets explicitly via `OXSHELF_ALLOW_INTERNAL_SSR=true` or explicit non-wildcard `ALLOWED_SSR_HOSTS` entries. |
| Book name sorting | PHP mixed numeric/string comparison (can cycle) | Plain name sorts group fully numeric names and compare other transliterated names lexically; numeric name sorts compare leading unsigned decimals | No action needed; sort order is deterministic across runs. |
| PDF engine | DomPDF (`php`) + optional `EXPORT_PDF_COMMAND`/`WKHTMLTOPDF` | Built-in `laravel-rust-pdf` (A4/Letter, `DejaVu Sans`, confined `storage/fonts/dompdf/*.ttf`) plus direct-argv `EXPORT_PDF_COMMAND` and `WKHTMLTOPDF` (when `ALLOW_UNTRUSTED_SERVER_FETCHING=true`) | Remove shell quotes/pipes from `EXPORT_PDF_COMMAND` if migrating an external command. |
| MCP server & OpenTelemetry | Not built into BookStack v26.09.3 | Built-in OAuth 2.1 MCP server (`/mcp`) and built-in OTLP/HTTP trace export (`OTEL_*`) | Set `MCP_ENABLED=false` if you do not want MCP enabled, or keep HTTPS `APP_URL` in production. |

## Next

- [CLI and operations](cli-and-operations.md) — maintenance commands, reverse proxy subpath mounts, systemd, and container recipes.
- [Troubleshooting](troubleshooting.md) — concrete fixes for upgrade preflight errors, MFA warnings, and theme blockers.
- [Tracking upstream](tracking-upstream.md) — how OxShelf rehearses live PHP BookStack upgrades in CI.
