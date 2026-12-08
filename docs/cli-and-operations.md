# CLI and operations

Run all 16 `bookstack:*` commands, upgrade tools, utility endpoints, OpenTelemetry tracing, reverse proxies, systemd services, and containers.

All subcommands read `<OXSHELF_DATA_DIR>/.env` merged with process environment variables (`OXSHELF_DATA_DIR` defaults to `.`). Maintenance commands never implicitly install a database; run `oxshelf migrate` or `oxshelf serve` first on a fresh database.

Short flags shared across maintenance commands: `-a` (`--all`), `-f` (`--force`), `-n` (`--no-interaction`), `-s` (`--slug`), `-v` (`--verbose`).

## Core CLI commands and flags

| Command / flag | Usage | Behaviour |
| --- | --- | --- |
| `--version`, `-V` | `oxshelf --version` | Prints `oxshelf <version>` and exits `0` with no filesystem or database I/O. |
| `--help`, `-h`, `help` | `oxshelf --help` | Prints global command usage without loading `.env` or connecting to the database. Pass `<command> --help` for per-command syntax. |
| `--healthcheck` | `oxshelf --healthcheck` | Reads `OXSHELF_LISTEN` and `APP_URL` mount path, normalizes wildcard `0.0.0.0` / `::` to `127.0.0.1` / `[::1]`, rejects non-loopback targets, sends a 3-second loopback `GET <mount>/status` check without following redirects, and exits `0` on HTTP `200` or `1` otherwise. |
| `serve` | `oxshelf serve` | Default when no subcommand is given. Validates transport policy, initializes logging and optional OpenTelemetry, boots or recognizes the database, logs any startup MFA/SSO warnings, loads services and runtime assets, binds `OXSHELF_LISTEN` (`127.0.0.1:8080` default), and drains cleanly on `SIGINT` or `SIGTERM`. |
| `migrate` | `oxshelf migrate` | Installs the 41-table BookStack v26.09.3 baseline (or recognizes an existing matching baseline) and applies additive `oxshelf_migrations` (`mcp_*` and one-time `access-mcp` seeding). |
| `reindex-search` | `oxshelf reindex-search` | Ensures migrations are applied and backfills `search_terms` across all entities. |
| `theme-migrate` | `oxshelf theme-migrate --preflight [path] [--json]` | Read-only static compatibility scanner for a BookStack theme directory (`APP_THEME` when `path` is omitted). Exits `0` when zero blockers are found and `1` otherwise. Does not require a database when `path` is supplied. |
| `oxshelf:migrate-from-bookstack` | `oxshelf oxshelf:migrate-from-bookstack [--dry-run\|--apply] [--json] [--rebuild-indexes] [--theme-path=<path>]` | Defaults to `--dry-run`. Audits database engine/collation, baseline schema/ledger, `mfa_values`, additive migrations, `local_secure_restricted` storage, and theme preflight. `--apply` runs additive OxShelf migrations; `--rebuild-indexes` requires `--apply` and rebuilds permissions, references, and search. |

## All 16 `bookstack:*` maintenance commands

Every `bookstack:*` command honors `DB_TABLE_PREFIX` and uses parameterized SQL.

| Command | Syntax | What it does |
| --- | --- | --- |
| `bookstack:assign-sort-rule` | `[sort-rule-id] [--all-books\|--books-without-sort\|--books-with-sort=<id>] [-n] [-f]` | Lists available sort rules when ID is omitted or `0`; otherwise assigns the chosen rule to matching books and re-sorts them. |
| `bookstack:cleanup-images` | `[-a] [-f] [-v] [-n]` | Dry-runs by default and reports unused images (preserving images referenced in pages, revisions, and user avatars). Pass `-a` to ignore revision references, `-v` to print paths, and `-f` to delete. |
| `bookstack:clear-activity` | `[-n]` | Removes all rows from `activities` using a transactional `DELETE` so `mcp_activity_attributions` cascades cleanly. |
| `bookstack:clear-revisions` | `[-a] [-n]` | Removes `version` rows from `page_revisions` (pass `-a` to also remove `update_draft` autosaves). |
| `bookstack:clear-views` | `[-n]` | Removes all rows from `views`. |
| `bookstack:copy-shelf-permissions` | `[-a\|--slug=<slug>] [-n] [-f]` | Copies permissions from one shelf (`--slug=<slug>`) or all shelves (`-a`) down to their child books. |
| `bookstack:create-admin` | `[--email=<address>] [--name=<name>] [--password=<password>] [--external-auth-id=<id>] [--generate-password] [--initial] [-n]` | Provisions an administrator account. Prompts interactively with hidden password input on Unix terminals; `--generate-password` creates and prints a 32-character alphanumeric password; `--initial` replaces the seeded placeholder admin (exits `2` if a non-default admin already exists). |
| `bookstack:delete-users` | `[-n] [-f]` | Deletes all non-admin, non-system users in batches after confirmation. |
| `bookstack:install-module` | `<location> [--replace\|--alongside] [-n]` | Installs a theme module ZIP from a local path or `https://` URL (via DNS-pinned `SsrUrlValidator`) into `themes/<APP_THEME>/modules/`, rejecting Zip Slip/symlinks and warning if PHP files are present. |
| `bookstack:refresh-avatar` | `[--id=<id>\|--email=<address>\|--users-without-avatars\|-a] [-f] [-n]` | Dry-runs by default; with `-f`, fetches avatars via `AVATAR_URL` through DNS-pinned `SsrUrlValidator` and validates them with `laravel-rust-image`. |
| `bookstack:regenerate-permissions` | `[--database=<connection>] [-n]` | Rebuilds `joint_permissions` for all entities and roles (`--database` must match `DB_CONNECTION`). |
| `bookstack:regenerate-references` | `[--database=<connection>] [-n]` | Rebuilds the outgoing `references` cross-link graph across all entities. |
| `bookstack:regenerate-search` | `[--database=<connection>] [-n]` | Rebuilds `search_terms` across all entities, printing progress. |
| `bookstack:reset-mfa` | `[--id=<id>\|--email=<address>] [-f] [-n]` | Resets all `mfa_values` for one user inside a domain-locked transaction, bumps `security_epoch`, revokes all active MCP OAuth grants, invalidates file sessions, and records `user_mfa_reset`. |
| `bookstack:update-url` | `<oldUrl> <newUrl> [-f] [-n]` | Validates both `http://`/`https://` URLs and replaces occurrences across `attachments`, `entity_page_data`, `entity_container_data`, `page_revisions`, `images`, `comments`, and decoded JSON strings in `settings`. Warns if `APP_URL` still differs from `<newUrl>`. |
| `bookstack:db-utf8mb4` | `[--database=<connection>] [-n]` | Prints SQL `ALTER DATABASE` and `ALTER TABLE` statements to convert baseline tables to `utf8mb4_unicode_ci` while preserving `users.external_auth_id` as `utf8mb4_bin` and skipping binary-collated `mcp_*` tables. |

## Utility and metadata endpoints

All five endpoints mount under `APP_URL`'s path prefix and run without mutating visitor sessions:

- **`GET <mount>/status`:** Checks database (`migrations` ledger non-empty), bounded cache roundtrip under `status_probe`, and ephemeral session write/read/delete without sending `Set-Cookie`. Returns `{"database":true,"cache":true,"session":true}` with HTTP `200` (or `500` if any check fails) and `Cache-Control: no-store`.
- **`GET <mount>/robots.txt`:** `text/plain; charset=utf-8`. Follows `ALLOW_ROBOTS` if set, or falls back to the `app-public` setting (`Disallow: /` by default).
- **`GET <mount>/manifest.json`:** Web app manifest with `app-name`, `app-color` / `app-color-dark` (using `APP_DEFAULT_DARK_MODE`), mount-scoped `scope`, and all 6 icon entries.
- **`GET <mount>/opensearch.xml`:** `application/opensearchdescription+xml; charset=utf-8` with XML-escaped `ShortName` (truncated to 16 display columns), localized description (`Accept-Language` when `APP_AUTO_LANG_PUBLIC=true`), icons, and `<APP_URL>/search?term={searchTerms}`.
- **`GET <mount>/licenses`:** CSP-nonce-safe HTML page showing OxShelf's MIT license, BookStack's MIT license and trademark notice, Lexical, TinyMCE, BookStack JS distribution, Google Material Icons, and Rust dependency notice.

## Built-in OpenTelemetry and graceful shutdown

OxShelf ships built-in OpenTelemetry trace export over pure-Rust OTLP/HTTP (`reqwest` + `rustls`). Export is disabled by default with zero outbound traffic until you set `OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`.

Enable OTLP/HTTP export in `.env`:

```dotenv
OTEL_EXPORTER_OTLP_ENDPOINT=https://otel.example.test:4318
OTEL_EXPORTER_OTLP_HEADERS=x-api-key=<percent-encoded-token>
OTEL_SERVICE_NAME=oxshelf-prod
OTEL_RESOURCE_ATTRIBUTES=deployment.environment.name=production
OTEL_TRACES_SAMPLER=parentbased_traceidratio
OTEL_TRACES_SAMPLER_ARG=0.25
```

Runtime behavior:

- **HTTP server spans:** Every request except `<mount>/status` creates an `http.request` server span with `http.request.method`, `url.path`, and `http.response.status_code` (setting `otel.status_code = ERROR` on 5xx). Incoming W3C `traceparent` and `tracestate` headers are extracted automatically.
- **PII and secret safety:** Query strings, cookies, `Authorization`, `baggage`, and request bodies are never recorded. Credential segments under `/password/reset/`, `/register/invite/`, `/register/confirm/`, and `/oauth/approve/` are replaced with `{redacted}` (even when percent-encoded).
- **No-redirect OTLP client:** The exporter refuses HTTP redirects so `307`/`308` responses cannot forward trace payloads or `OTEL_EXPORTER_OTLP_*HEADERS` to another origin.
- **Graceful `SIGINT`/`SIGTERM` shutdown:** `oxshelf serve` installs Unix `SIGINT` and `SIGTERM` handlers, stops accepting new connections, drains active HTTP requests, and then drops the telemetry `LogGuard` so the batch span exporter flushes buffered spans before exiting.

## Cookbook recipes

### Reverse proxy with a subpath mount

**Goal:** Serve OxShelf behind nginx at `https://wiki.example.test/kb` while keeping OAuth 2.1 MCP discovery working at the origin's `/.well-known/` paths.

**Setup:** Set `APP_URL=https://wiki.example.test/kb`, `OXSHELF_LISTEN=127.0.0.1:8080`, and `SESSION_SECURE_COOKIE=true` in `.env`. Keep `FILE_UPLOAD_SIZE_LIMIT` (default `50` MiB) aligned with nginx's `client_max_body_size`.

**Complete configuration:**

```nginx
server {
    listen 443 ssl http2;
    server_name wiki.example.test;

    ssl_certificate     /etc/ssl/certs/wiki.example.test.pem;
    ssl_certificate_key /etc/ssl/private/wiki.example.test.key;

    client_max_body_size 50m;

    # Mount-aware OAuth 2.1 discovery for MCP sits at origin /.well-known/
    location = /.well-known/oauth-protected-resource/kb/mcp {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    location = /.well-known/oauth-authorization-server/kb {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    location = /kb {
        return 301 /kb/;
    }

    location /kb/ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 60s;
    }
}
```

**How it works and pitfalls:** Do not add a trailing slash to `proxy_pass http://127.0.0.1:8080;` — OxShelf mounts its own router at `/kb` from `APP_URL` and expects the `/kb/...` prefix intact. If you forget to proxy the two `/.well-known/oauth-*` routes at the origin root, web browsing and the REST API still work, but OAuth 2.1 MCP clients cannot auto-discover the authorization server.

### Systemd service unit

**Goal:** Run OxShelf as an unprivileged systemd daemon with state isolated in `/srv/oxshelf` and clean `SIGTERM` shutdown.

**Setup:** Install the binary to `/usr/local/bin/oxshelf`, create a system account `oxshelf`, place your `0600` `.env` file in `/srv/oxshelf/.env`, and ensure `/srv/oxshelf` is owned by `oxshelf:oxshelf`.

**Complete unit file (`/etc/systemd/system/oxshelf.service`):**

```systemd
[Unit]
Description=OxShelf knowledge base
After=network-online.target mariadb.service mysql.service
Wants=network-online.target

[Service]
Type=simple
User=oxshelf
Group=oxshelf
WorkingDirectory=/srv/oxshelf
Environment=OXSHELF_DATA_DIR=/srv/oxshelf
Environment=OXSHELF_LISTEN=127.0.0.1:8080
ExecStart=/usr/local/bin/oxshelf serve
Restart=on-failure
RestartSec=5
TimeoutStopSec=30
KillSignal=SIGTERM

NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/srv/oxshelf

[Install]
WantedBy=multi-user.target
```

Enable and verify:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now oxshelf
sudo -u oxshelf OXSHELF_DATA_DIR=/srv/oxshelf /usr/local/bin/oxshelf --healthcheck
```

**How it works and pitfalls:** `PrivateTmp=true` gives the service a private `/tmp` for embedded runtime asset staging (`0700`) and temporary upload/PDF spools, while `ProtectSystem=strict` plus `ReadWritePaths=/srv/oxshelf` confines writes to `OXSHELF_DATA_DIR`. Run `oxshelf migrate` or maintenance commands as the same `oxshelf` user (`sudo -u oxshelf OXSHELF_DATA_DIR=/srv/oxshelf /usr/local/bin/oxshelf <command>`) so created cache, session, and upload files keep the right ownership.

### Container deployment with `/data` volume

**Goal:** Build and run OxShelf in a non-root container using the repository [`Dockerfile`](../Dockerfile) with all persistent state mounted at `/data`.

**Setup:** From a repository checkout, build a release Linux binary matching the container architecture and assemble the local image (the root [`Dockerfile`](../Dockerfile) uses digest-pinned `ubuntu:24.04`, installs `ca-certificates` and `tzdata`, sets `OXSHELF_LISTEN=0.0.0.0:8080`, `OXSHELF_DATA_DIR=/data`, `USER 65532:65532`, `VOLUME ["/data"]`, and `HEALTHCHECK CMD ["/opt/app/oxshelf", "--healthcheck"]`).

**Complete commands:**

```sh
# 1. Build the release binary and a local container image
cargo build --locked --release -p oxshelf --bin oxshelf
docker build --tag oxshelf:local -f - . <<'DOCKERFILE'
FROM ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data /opt/app \
    && chown 65532:65532 /data
COPY target/release/oxshelf /opt/app/oxshelf
WORKDIR /data
ENV TZ=UTC
ENV OXSHELF_LISTEN=0.0.0.0:8080
ENV OXSHELF_DATA_DIR=/data
EXPOSE 8080
VOLUME ["/data"]
USER 65532:65532
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 CMD ["/opt/app/oxshelf", "--healthcheck"]
ENTRYPOINT ["/opt/app/oxshelf"]
CMD ["serve"]
DOCKERFILE

# 2. Prepare host volume, install your database CA bundle (if using a private CA),
#    and create a private 0600 container-specific .env owned by UID/GID 65532 before writing secrets.
#    Use a DB_HOST reachable from the container network (not 127.0.0.1 unless using --network host),
#    and keep OXSHELF_LISTEN=0.0.0.0:8080 so Docker's published port reaches OxShelf.
install -d -m 0750 -o 65532 -g 65532 /srv/oxshelf-data
install -m 0644 -o 65532 -g 65532 /path/to/your/db-ca.pem /srv/oxshelf-data/db-ca.pem
install -m 0600 -o 65532 -g 65532 /dev/null /srv/oxshelf-data/.env
cat >/srv/oxshelf-data/.env <<'EOF'
APP_ENV=production
APP_URL=https://wiki.example.test
APP_KEY=base64:<32-byte-base64-key>
APP_TIMEZONE=UTC

DB_CONNECTION=mysql
DB_HOST=mariadb.internal
DB_PORT=3306
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_PASSWORD=<strong-password>
DB_SSL_MODE=verify_identity
DB_SSL_CA=/data/db-ca.pem

OXSHELF_LISTEN=0.0.0.0:8080
EOF

# 3. Initialize schema and admin account, then start the container
#    OxShelf automatically reads /data/.env from OXSHELF_DATA_DIR=/data.
docker run --rm -v /srv/oxshelf-data:/data \
  oxshelf:local migrate

docker run --rm -it -v /srv/oxshelf-data:/data \
  oxshelf:local bookstack:create-admin

docker run -d --name oxshelf \
  -p 127.0.0.1:8080:8080 \
  -v /srv/oxshelf-data:/data \
  oxshelf:local
```

**How it works and pitfalls:** Because the binary embeds all read-only assets, `/data` holds only your `.env`, `storage/`, `public/uploads/`, optional `themes/`, and any CA bundle such as `/data/db-ca.pem`. Do not blindly reuse a host `.env` that sets `DB_HOST=127.0.0.1` or `OXSHELF_LISTEN=127.0.0.1:8080`: inside a bridged container, `127.0.0.1` refers to the container's own loopback interface, so neither a host database nor Docker's `-p 127.0.0.1:8080:8080` port mapping will connect. Keep `/srv/oxshelf-data` and `/srv/oxshelf-data/.env` owned by `65532:65532` (`0600` on `.env`) and avoid symlinks inside `/data` so Unix `O_NOFOLLOW` confinement checks pass. Because `HEALTHCHECK` invokes `/opt/app/oxshelf --healthcheck` (which normalizes `0.0.0.0:8080` to `127.0.0.1:8080` internally), no `curl` or shell is needed in the container image.
