# Cookbook

Copy practical deployment and integration recipes for enterprise SSO, OAuth 2.1 MCP page edits, S3 uploads, REST API automation, and visual theme migration.

For reverse proxy subpath mounts (nginx), systemd service hardening, and `/data` container setups, see the deployment recipes in [CLI and operations](cli-and-operations.md#cookbook-recipes).

## 1. Configure OIDC SSO with group-to-role sync

Sign users in through an OpenID Connect identity provider (such as Keycloak, Authentik, or Okta) and map a nested JWT roles claim onto BookStack roles via `GroupSyncService`:

```dotenv
APP_ENV=production
APP_URL=https://wiki.example.test
APP_KEY=base64:<32-byte-base64-key>

AUTH_METHOD=oidc
OIDC_NAME="Company SSO"
OIDC_CLIENT_ID=oxshelf-wiki
OIDC_CLIENT_SECRET=<client-secret>
OIDC_ISSUER=https://idp.example.test/realms/main
OIDC_ISSUER_DISCOVER=true
OIDC_ALLOWED_ALGS=RS256,ES256
OIDC_END_SESSION_ENDPOINT=true

OIDC_USER_TO_GROUPS=true
OIDC_GROUPS_CLAIM=realm_access.roles
OIDC_REMOVE_FROM_GROUPS=true
```

- **Hardening tip:** Set a distinct, non-guessable `external_auth_id` on the `admin` role in BookStack role settings before enabling `OIDC_USER_TO_GROUPS=true`; otherwise an empty `external_auth_id` matches a group literally named `admin`.
- **Debugging:** Temporarily set `OIDC_DUMP_USER_DETAILS=true` in a staging environment to inspect validated claims JSON (never leave it enabled in production—OxShelf logs a startup warning). See [laravel-rust-oidc](https://oss.bowerbird.si/oidc/) for underlying OIDC verification details.

## 2. Configure encrypted LDAPv3 or SAML 2.0 SSO

OxShelf enforces encrypted LDAPv3 (StartTLS on `ldap://` or implicit TLS on `ldaps://`) and strict SHA-256+ XML signatures on SAML 2.0.

### LDAPS with a private CA and group sync

```dotenv
AUTH_METHOD=ldap
LDAP_SERVER=ldaps://directory.example.test:636
LDAP_TLS_CA_CERT=/srv/oxshelf/directory-ca.pem
LDAP_DN="cn=oxshelf-bind,ou=service,dc=example,dc=test"
LDAP_PASS=<bind-password>
LDAP_BASE_DN="ou=people,dc=example,dc=test"
LDAP_USER_FILTER="(&(uid={user}))"
LDAP_ID_ATTRIBUTE=uid
LDAP_EMAIL_ATTRIBUTE=mail
LDAP_DISPLAY_NAME_ATTRIBUTE=cn
LDAP_USER_TO_GROUPS=true
LDAP_GROUP_ATTRIBUTE=memberOf
LDAP_REMOVE_FROM_GROUPS=false
```

For port 389 with mandatory StartTLS, use `LDAP_SERVER=ldap://directory.example.test:389` and leave `LDAP_START_TLS` unset (or `true`). Never set `LDAP_TLS_INSECURE=true` in production—supply `LDAP_TLS_CA_CERT` instead. See [laravel-rust-ldap](https://oss.bowerbird.si/ldap/) for filter escaping and Active Directory details.

### SAML 2.0 with HTTPS metadata autoload

```dotenv
AUTH_METHOD=saml2
SAML2_NAME="Enterprise SAML"
SAML2_IDP_ENTITYID=https://idp.example.test/saml/metadata.xml
SAML2_AUTOLOAD_METADATA=true
SAML2_EMAIL_ATTRIBUTE=email
SAML2_DISPLAY_NAME_ATTRIBUTES="givenName|sn"
SAML2_USER_TO_GROUPS=true
SAML2_GROUP_ATTRIBUTE=groups
```

Keep `APP_KEY` configured (required to encrypt the 10-second single-use ACS handoff) and configure your IdP to sign responses or assertions with SHA-256+ without XML encryption (`wantAssertionsEncrypted` and encrypted NameIDs are rejected). See [laravel-rust-saml2](https://oss.bowerbird.si/saml2/) for signature verification details.

## 3. Connect an MCP client and edit a page with optimistic locking

1. Discover the OAuth 2.1 authorization server metadata from the origin root (even when OxShelf is mounted under a subpath such as `/kb`):

```sh
curl -sS https://wiki.example.test/.well-known/oauth-protected-resource/mcp
```

2. After completing PKCE S256 OAuth authorization with scopes `mcp:read mcp:write`, read the current page and record its `revision_count`:

```sh
curl -sS https://wiki.example.test/mcp \
  -H "Authorization: Bearer <oauth-access-token>" \
  -H "Accept: application/json, text/event-stream" \
  -H "Content-Type: application/json" \
  -d '{
    "jsonrpc": "2.0",
    "id": 1,
    "method": "tools/call",
    "params": {
      "name": "get_page",
      "arguments": { "id": 42 }
    }
  }'
```

3. Submit `update_page` passing `expected_revision_count` from step 2 so concurrent human edits are never overwritten silently:

```sh
curl -sS https://wiki.example.test/mcp \
  -H "Authorization: Bearer <oauth-access-token>" \
  -H "Accept: application/json, text/event-stream" \
  -H "Content-Type: application/json" \
  -d '{
    "jsonrpc": "2.0",
    "id": 2,
    "method": "tools/call",
    "params": {
      "name": "update_page",
      "arguments": {
        "id": 42,
        "expected_revision_count": 3,
        "html": "<p>Updated runbook step.</p>",
        "summary": "Clarify backup command"
      }
    }
  }'
```

If another user saved the page first, `result.structuredContent` returns `{"error": "revision_conflict", "current_revision_count": 4, "updated_at": "..."}` without modifying the page; re-run `get_page` and reconcile before retrying. See [MCP and REST API](mcp-and-api.md) and [laravel-rust-mcp-oauth](https://oss.bowerbird.si/mcp-oauth/).

## 4. Store uploads in S3-compatible object storage

Configure SigV4 object storage for uploaded gallery images and private file attachments while keeping system logos in `<OXSHELF_DATA_DIR>/public/uploads/images/system/`:

```dotenv
STORAGE_TYPE=s3
STORAGE_S3_KEY=<access-key-id>
STORAGE_S3_SECRET=<secret-access-key>
STORAGE_S3_BUCKET=wiki-media
STORAGE_S3_REGION=eu-central-1
STORAGE_S3_ENDPOINT=https://s3.example.test
STORAGE_S3_USE_PATH_STYLE_ENDPOINT=true
STORAGE_URL=https://cdn.example.test/wiki-media
FILE_UPLOAD_SIZE_LIMIT=50
```

- When using standard AWS S3 without a custom endpoint, omit `STORAGE_S3_ENDPOINT` and `STORAGE_S3_USE_PATH_STYLE_ENDPOINT` (defaults to virtual-host style unless the bucket name contains dots).
- System icons and site logos remain on local disk inside `public/uploads/images/system/`, so always include `public/uploads/` in host backups alongside bucket snapshots.
- To keep images private on local disk instead of S3, use `STORAGE_IMAGE_TYPE=local_secure_restricted` and ensure `<OXSHELF_DATA_DIR>/storage/uploads/images` has no symlinks in its path.

## 5. Automate REST API search, page creation, and exports

Create an API token for an account holding `access-api` (plus `content-export` for export routes) under `/api-tokens/{userId}/create`, then pass `Authorization: Token <token_id>:<secret>` without any browser session cookie:

```sh
export OXSHELF_TOKEN="<token-id>:<token-secret>"

# Search pages matching a query
curl -fsS -H "Authorization: Token ${OXSHELF_TOKEN}" \
  "https://wiki.example.test/api/search?query=onboarding&count=10"

# Create a page inside book 7
curl -fsS -X POST -H "Authorization: Token ${OXSHELF_TOKEN}" \
  -H "Content-Type: application/json" \
  "https://wiki.example.test/api/pages" \
  -d '{"book_id": 7, "name": "Release checklist", "html": "<p>Run migrations before restart.</p>"}'

# Export book 7 as a PDF and as a portable BookStack ZIP archive
curl -fsS -H "Authorization: Token ${OXSHELF_TOKEN}" \
  -o book-7.pdf "https://wiki.example.test/api/books/7/export/pdf"

curl -fsS -H "Authorization: Token ${OXSHELF_TOKEN}" \
  -o book-7.zip "https://wiki.example.test/api/books/7/export/zip"
```

Do not attach a browser cookie jar (`-b`) alongside `Authorization: Token ...`: session cookies take precedence over API tokens on `/api/*` and reject non-`GET` calls with HTTP `403`.

## 6. Migrate a BookStack theme with `theme-migrate` and `oxshelf-theme.json`

1. Scan an existing theme directory offline before enabling `APP_THEME`:

```sh
oxshelf theme-migrate --preflight themes/acme --json
```

2. Convert any `.blade.php` templates to `.blade.html` (for [oxblade](https://oss.bowerbird.si/oxblade/)) and replace `functions.php` view hooks with `<OXSHELF_DATA_DIR>/themes/acme/oxshelf-theme.json`:

```json
{
  "render_before": [
    { "target_view": "layouts.parts.header-links", "local_view": "custom-before" }
  ],
  "render_after": [
    { "target_view": "layouts.parts.header-links", "local_view": "custom-after" }
  ],
  "view_blocks": [
    {
      "id": "acme-notice",
      "location": "home-default",
      "default_position": "left",
      "label": "Team notice",
      "template": "custom-block"
    }
  ]
}
```

Place `custom-before.blade.html`, `custom-after.blade.html`, and `custom-block.blade.html` inside `<OXSHELF_DATA_DIR>/themes/acme/` (regular files only, no symlinks), set `APP_THEME=acme` in `.env`, and confirm `oxshelf theme-migrate --preflight` exits `0`.

## 7. Enable local Ollama hybrid search with PostgreSQL `pgvector`

Combine exact permission-filtered lexical search with self-hosted semantic embeddings without sending wiki text to external APIs or widening `ALLOWED_SSR_HOSTS`:

1. Enable `pgvector` once in PostgreSQL and pull a local embedding model:

```sh
psql -d oxshelf -c "CREATE EXTENSION IF NOT EXISTS vector;"
ollama pull nomic-embed-text
```

2. Add the dedicated embeddings settings to `<OXSHELF_DATA_DIR>/.env`:

```dotenv
EMBEDDINGS_PROVIDER=ollama
EMBEDDINGS_ENDPOINT=http://127.0.0.1:11434/api/embed
EMBEDDINGS_MODEL=nomic-embed-text
EMBEDDINGS_ALLOW_INTERNAL=true
EMBEDDINGS_ALLOW_INSECURE_HTTP=true
EMBEDDINGS_TIMEOUT_SECS=15
EMBEDDINGS_MIN_SIMILARITY=0.25
```

3. Run migrations (which detect `pgvector` and wire the native vector mirror) and backfill existing pages:

```sh
oxshelf migrate
oxshelf search:reindex-embeddings --batch-size=64 --json
```

See [Hybrid search and near-duplicates](hybrid-search.md) for the strict zero-delta permission invariant and OpenAI-compatible endpoints.

## 8. Schedule hourly and daily watch digests with systemd timers

Run `oxshelf notifications:send-digests` as the unprivileged `oxshelf` service user so users who pick **Hourly** or **Daily** on `/my-account/notifications` receive batched, permission-reverified digest emails:

`/etc/systemd/system/oxshelf-digests-hourly.service`:

```ini
[Unit]
Description=OxShelf hourly watch digests
After=network-online.target

[Service]
Type=oneshot
User=oxshelf
Group=oxshelf
WorkingDirectory=/srv/oxshelf
Environment=OXSHELF_DATA_DIR=/srv/oxshelf
ExecStart=/usr/local/bin/oxshelf notifications:send-digests --cadence=hourly --json
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/srv/oxshelf
```

`/etc/systemd/system/oxshelf-digests-hourly.timer`:

```ini
[Unit]
Description=Run OxShelf hourly watch digests

[Timer]
OnCalendar=hourly
RandomizedDelaySec=60
Persistent=true

[Install]
WantedBy=timers.target
```

Create a matching `oxshelf-digests-daily.service` (with `--cadence=daily --json`) and `oxshelf-digests-daily.timer` (`OnCalendar=*-*-* 07:00:00`, `RandomizedDelaySec=300`), then enable both timers:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now oxshelf-digests-hourly.timer oxshelf-digests-daily.timer
```

## 9. Cut over a BookStack MySQL database to PostgreSQL or SQLite

After freezing PHP writes and taking a coordinated backup of the MySQL database, `storage/`, `public/uploads/`, and `.env`, migrate directly to a blank PostgreSQL database with full checksum verification:

```sh
oxshelf migrate-db \
  --from="mysql://bookstack:<pw>@127.0.0.1:3306/bookstack" \
  --to="postgres://oxshelf:<pw>@127.0.0.1:5432/oxshelf" \
  --app-url="https://wiki.example.test/kb" \
  --confirm-offline-source \
  --verify
```

Confirm `"matched":true` in the JSON report, update `DB_CONNECTION=pgsql` and target credentials in `.env` (keeping `APP_KEY` and `APP_URL` unchanged), and start `oxshelf serve`. See [Multi-database engines and `migrate-db`](multi-database.md) for SQLite targets, `--verify-only`, and `--abort-cleanup`.

## 10. Limit sign-in to members of a GitHub organization

Let only members of your GitHub organizations sign in, with GitHub as the only way in. Follow the
[members-only reader recipe](github-sign-in.md#recipe-a-members-only-reader). It lists every setting a
private wiki needs together: the organization list, GitHub-only mode, public access, image storage, MCP and
the default role.

## Next steps

- Look up every environment variable in [Configuration](configuration.md).
- Configure reverse proxies, systemd, containers, and OpenTelemetry in [CLI and operations](cli-and-operations.md).
- Review receiver HMAC verification examples in [Signed webhooks, delivery logs, and watch digests](webhooks-and-digests.md).
- Plan a BookStack v26.09.3 cutover in [Migrating from PHP](migrating-from-php.md).
- Diagnose startup, SSO, storage, and theme errors in [Troubleshooting](troubleshooting.md).
