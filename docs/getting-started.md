# Getting started

Install OxShelf, configure a MySQL 8.0+ or MariaDB 10.6+ database, create an administrator account, and start serving your wiki.

## Prerequisites

- **Database:** MySQL 8.0+ (providing `utf8mb4_0900_bin`) or MariaDB 10.6+ (providing `utf8mb4_nopad_bin`), configured with a database using `utf8mb4` and `utf8mb4_unicode_ci`. OxShelf v1 supports MySQL and MariaDB only.
- **Toolchain (for source builds):** Rust matching the workspace MSRV in `Cargo.toml` and Git.
- **Optional reverse proxy:** Use HTTPS in front of OxShelf for production deployments. When `MCP_ENABLED=true` (the default), OxShelf requires an `https://` `APP_URL` whenever `APP_ENV` is not `local` or `testing`.

## Install

Install the single binary from crates.io:

```sh
cargo install --locked oxshelf
```

Or use one of the prebuilt distribution channels:

- **Prebuilt Linux archives (`x86_64` and `aarch64`):** Download a verified tarball from [GitHub Releases](https://github.com/bowerbird-si/oxshelf/releases) and extract the `oxshelf` binary.
- **OCI container image:** Pull `ghcr.io/bowerbird-si/oxshelf:0.1.0` (see [Container deployment with `/data` volume](cli-and-operations.md#container-deployment-with-data-volume)).
- **From source:**
  ```sh
  git clone https://github.com/bowerbird-si/oxshelf.git
  cd oxshelf
  cargo build --locked --release -p oxshelf --bin oxshelf
  ```

## Create a minimal `.env`

Create a database and application user in MySQL or MariaDB:

```sql
CREATE DATABASE oxshelf CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'oxshelf'@'127.0.0.1' IDENTIFIED BY '<db-password>';
GRANT ALL PRIVILEGES ON oxshelf.* TO 'oxshelf'@'127.0.0.1';
FLUSH PRIVILEGES;
```

Create a data directory for your deployment state and write a private `.env` file inside it. Keep `DB_PASSWORD` and `APP_KEY` in the process environment or in a `0600` `.env` file; process environment variables override `.env`.

```dotenv
APP_ENV=local
APP_URL=http://127.0.0.1:8080/wiki
APP_KEY=base64:<32-random-bytes-base64>

OXSHELF_LISTEN=127.0.0.1:8080

DB_CONNECTION=mysql
DB_HOST=127.0.0.1
DB_PORT=3306
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_PASSWORD=<db-password>
DB_TABLE_PREFIX=

MAIL_DRIVER=log
```

Generate a 32-byte base64 `APP_KEY` with OpenSSL or any CSPRNG:

```sh
printf 'APP_KEY=base64:%s\n' "$(openssl rand -base64 32)"
```

`APP_KEY` is required for MFA enrollment and verification and for SAML2 ACS handoffs. Leaving `APP_ENV` unset or empty defaults to `production`, which enforces `https://` on `APP_URL` unless `MCP_ENABLED=false`.

For multi-worker deployments, set the same `APP_KEY` on every worker so they can verify each other's audit snapshots. The random fallback only works with a single worker.

## First boot

Point `OXSHELF_DATA_DIR` at your deployment directory (or run from that directory, since `OXSHELF_DATA_DIR` defaults to `.`), initialize the database schema, create an administrator account, and start the server:

```sh
export OXSHELF_DATA_DIR=/srv/oxshelf
oxshelf migrate
oxshelf bookstack:create-admin
oxshelf serve
```

When running from a source checkout without installing, prefix each subcommand with `cargo run --locked -p oxshelf --`:

```sh
cargo run --locked -p oxshelf -- migrate
cargo run --locked -p oxshelf -- bookstack:create-admin
cargo run --locked -p oxshelf -- serve
```

What each step does:

1. `oxshelf migrate` acquires a MySQL advisory lock, installs all 41 BookStack v26.09.3 baseline tables, seeds default roles and the 103-entry migration ledger (or recognizes a matching existing BookStack baseline without altering its rows), and applies OxShelf's additive `oxshelf_migrations` tables (`mcp_*` and one-time `access-mcp` permission seeding).
2. `oxshelf bookstack:create-admin` prompts for an email address, display name, and password (hidden on Unix terminals; minimum 8 Unicode characters, maximum 71 UTF-8 bytes, no NUL). Fresh installs seed BookStack's placeholder admin row with an unusable `!` password, so run `bookstack:create-admin` before signing in. Use `--initial` to update that seeded admin account in place, or omit it to add a new administrator.
3. `oxshelf serve` validates transport settings, boots the database, prints any startup MFA or SSO debug warnings, binds `OXSHELF_LISTEN` (default `127.0.0.1:8080`), and mounts all web, REST API, and MCP routes under the path in `APP_URL`.

Verify that database, cache, and session storage are working:

```sh
curl --fail http://127.0.0.1:8080/wiki/status
# {"database":true,"cache":true,"session":true}
```

You can also probe the running server locally without `curl`:

```sh
oxshelf --healthcheck
```

## Embedded runtime assets and `OXSHELF_DATA_DIR`

The compiled `oxshelf` binary embeds BookStack's read-only views (`resources/views/`), SVG icons (`resources/icons/`), 53 JSON translation catalogs (`lang/`), license texts, and unmodified JavaScript, CSS, and TinyMCE bundles (`public/dist/`, `public/libs/tinymce/`, and root images).

At startup, `RuntimeAssets::resolve` checks `OXSHELF_DATA_DIR`:

- If all manifest asset paths already exist on disk under `OXSHELF_DATA_DIR`, OxShelf reads them directly without extraction.
- Otherwise (the normal case for installed binaries and containers), OxShelf extracts the verified embedded archive into a process-private `0700` temporary staging directory (`0600` files) and removes it when the server stops.

Operator-owned mutable state always stays inside `OXSHELF_DATA_DIR`:

- `.env` — deployment configuration
- `storage/framework/cache/data` — file cache
- `storage/framework/sessions` — file sessions
- `storage/uploads/images` — secure and restricted image uploads (`local_secure`, `local_secure_restricted`)
- `storage/uploads/files` — private attachments and pending ZIP imports
- `storage/fonts/dompdf` — optional `.ttf` fonts for built-in PDF exports
- `public/uploads/images` — public image uploads (`local` mode) and system logos
- `themes/<APP_THEME>/` — optional Visual Theme overrides and modules

## Rust library quickstart

The workspace example [`crates/oxshelf/examples/quickstart.rs`](../crates/oxshelf/examples/quickstart.rs) parses BookStack-compatible settings and builds a mount-confined status URL without opening a database connection:

```sh
cargo run --locked -p oxshelf --example quickstart
```

```rust
//! Configures OxShelf and shows the health URL without opening a DB connection.

use oxshelf_core::config::OxShelfConfig;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb")])?;
    println!("OxShelf {} at {}", oxshelf::version(), config.url(&["status"])?);
    Ok(())
}
```

## Next

- [Configuration](configuration.md) — full environment variable reference, defaults, and `ConfigError` rules.
- [CLI and operations](cli-and-operations.md) — maintenance commands, reverse proxy subpath mounts, systemd units, containers, and OpenTelemetry.
- [Migrating from PHP](migrating-from-php.md) — step-by-step runbook for cutting over an existing BookStack v26.09.3 database.
- [MCP and REST API](mcp-and-api.md) — REST token authentication and connecting OAuth 2.1 MCP clients.
