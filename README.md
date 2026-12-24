# oxshelf

<!-- kit:badges -->
[![CI](https://img.shields.io/github/actions/workflow/status/bowerbird-si/oxshelf/ci.yml?branch=main&style=flat&logo=githubactions&logoColor=white&label=CI)](https://github.com/bowerbird-si/oxshelf/actions/workflows/ci.yml) [![status: alpha](https://img.shields.io/badge/status-alpha-orange?style=flat)](#status-and-licence) [![crates.io](https://img.shields.io/crates/v/oxshelf?style=flat&logo=rust&label=crates.io)](https://crates.io/crates/oxshelf) [![docs.rs](https://img.shields.io/docsrs/oxshelf?style=flat&logo=docsdotrs&label=docs.rs)](https://docs.rs/oxshelf) [![PHP parity: full](https://img.shields.io/badge/parity-full%20%C2%B7%2035%20fixtures-brightgreen?style=flat&logo=php)](#php-parity) [![MSRV 1.99](https://img.shields.io/badge/MSRV-1.99-blue?style=flat&logo=rust)](#compatibility) [![Licence: MIT AND Apache-2.0 AND BSD-3-Clause AND ISC AND OFL-1.1](https://img.shields.io/badge/licence-MIT%20AND%20Apache--2.0%20AND%20BSD--3--Clause%20AND%20ISC%20AND%20OFL--1.1-blue?style=flat)](#status-and-licence) [![Discord](https://img.shields.io/badge/community-Discord-5865F2?style=flat&logo=discord)](https://bowerbird.si/community)
<!-- /kit:badges -->

Rust port of [`github.com/BookStackApp/BookStack`](https://github.com/BookStackApp/BookStack): self-hosted knowledge base and wiki built on Laravel for Rust.

## Install

<!-- kit:install -->
- Install from crates.io with `cargo install --locked oxshelf`.
- Download an archive for your platform from [GitHub Releases](https://github.com/bowerbird-si/oxshelf/releases).
- Run the image with `docker run ghcr.io/bowerbird-si/oxshelf:0.6.0`.
<!-- /kit:install -->

Note: the GHCR container image is not publicly pullable yet ([#65](https://github.com/bowerbird-si/oxshelf/issues/65)). Until package visibility is set to public, install from crates.io, download an archive from GitHub Releases, or build from source (`cargo build --locked --release -p oxshelf --bin oxshelf`).

For container deployments with persistent `/data` volumes and required database/URL environment variables, follow the [container recipe in CLI and Operations](docs/cli-and-operations.md#container-deployment-with-data-volume).

## Quick start

Run the example without a database.

```sh
cargo run -p oxshelf --example quickstart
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

CI builds and runs the [example](crates/oxshelf/examples/quickstart.rs).
From a checkout with PostgreSQL, SQLite, MySQL 8.0+, or MariaDB 10.6+ configured, run `cargo run --locked -p oxshelf -- serve`
to initialize or recognize the BookStack v26.09.3 baseline and serve the wiki under `APP_URL`. OxShelf
embeds its templates, icons, 53 locales, and strict-CSP Inertia.js + Vue 3 frontend bundles in a single executable and includes standard
authentication, TOTP and backup-code MFA, OIDC, all 10 Socialite drivers, GitHub sign-in limited to members of
GitHub organizations (optionally the only sign-in), encrypted LDAP, SAML 2.0,
a TipTap v3 block editor and CodeMirror 6 Markdown source editor (with legacy Lexical/TinyMCE compatibility, strict-CSP Mermaid, and drawings),
threaded comments, nested sub-pages, `[[wikilinks]]`, backlinks, hover previews, a local knowledge graph, workflow status,
full-text and optional zero-delta permission-strict RRF hybrid search (`pgvector` / Ollama / OpenAI-compatible) plus near-duplicate detection,
media storage modes, the BookStack REST API with OpenAPI 3.1 (`/api/openapi.json`), self-hosted strict-CSP Scalar (`/api/reference`), and legacy `/api/docs`,
HMAC-SHA256 signed webhooks with secret rotation and a live delivery inspector, audit logging, queued notifications and watch digests,
HTML/PDF/Markdown/plaintext/ZIP exports, portable ZIP import, visual revision diffs, the Visual Theme System and ViewBlocks,
a built-in OAuth 2.1 MCP server, `oxshelf migrate-db`, all 16 `bookstack:*` maintenance commands plus `oxshelf:migrate-from-bookstack`,
`search:reindex-embeddings`, `notifications:send-digests`, and optional OpenTelemetry OTLP/HTTP trace export.

## Installation and configuration

See the [documentation](docs/index.md) for [getting started](docs/getting-started.md),
[block editor and authoring](docs/editor-and-authoring.md),
[sub-pages and knowledge graph](docs/knowledge-graph.md),
[hybrid search](docs/hybrid-search.md),
[Markdown folder mirror](docs/markdown-mirror.md),
[signed webhooks and watch digests](docs/webhooks-and-digests.md),
[multi-database and `migrate-db`](docs/multi-database.md),
[configuration](docs/configuration.md), [CLI and operations](docs/cli-and-operations.md),
[GitHub sign-in for an organization](docs/github-sign-in.md),
[MCP and REST API](docs/mcp-and-api.md), and [migrating from PHP BookStack](docs/migrating-from-php.md).

## PHP parity

<!-- kit:parity -->
Follows [github.com/BookStackApp/BookStack](https://github.com/BookStackApp/BookStack) v26.09.3 (commit `bf680915b6db`).

| Parity level | Abilities | Covered | Diverged | Planned | PHP fixtures | Last verified |
| --- | --- | --- | --- | --- | --- | --- |
| full | 28 | 25 | 3 | 0 | 35 | 2026-12-08 |

Fixtures are generated by PHP itself: PHP 8.4, bookstackapp/bookstack 26.09.3.

Every ability is listed in [`parity.toml`](https://github.com/bowerbird-si/oxshelf/blob/main/parity.toml), with the tests that cover it or the reason it differs.
<!-- /kit:parity -->

## Differences from PHP

- **Logical Theme System PHP hooks (`themes.logical_php_hooks`, `diverged`):** OxShelf does not embed a PHP runtime and never executes `functions.php` or inline PHP in `.blade.php` templates. Visual themes (`.blade.html`, JSON catalogs, icons, `public/`, and modules), `oxshelf-theme.json` adjacent view includes and `ViewBlock` declarations, and typed Rust `ThemeViews`/`DomainHook` hooks replace PHP hooks; run `oxshelf theme-migrate --preflight` before migrating a theme.
- **LDAPv2 and plaintext LDAP (`access.sso.ldap_v2`, `diverged`):** OxShelf is LDAPv3-only (`LDAP_VERSION` defaults to `3`; `LDAP_VERSION=2` is rejected when establishing connections) and enforces StartTLS on `ldap://` or implicit TLS on `ldaps://` (`LDAP_START_TLS=false` on `ldap://` fails closed).
- **SAML 2.0 XML encryption and non-strict overrides (`access.sso.saml2_encrypted`, `diverged`):** OxShelf supports signed SAML 2.0 responses and assertions using SHA-256+ with strict XML validation, and rejects encrypted assertions, encrypted NameIDs (`wantAssertionsEncrypted`, `nameIdEncrypted`, `wantNameIdEncrypted`), SHA-1 signatures, fingerprint-only certificates, and `strict: false` / `wantXMLValidation: false` OneLogin overrides.

See [Migrating from PHP](docs/migrating-from-php.md) for the full comparison table and cutover runbook.

## Compatibility

<!-- kit:compatibility -->
| Crate | Framework | Lowest supported | Latest tested | MSRV |
| --- | --- | --- | --- | --- |
| `oxshelf` | `laravel-rust` 0.5 | 0.5.0 | 0.5.0 | 1.99 |
| `oxshelf-cache` | none | — | — | 1.99 |
| `oxshelf-core` | none | — | — | 1.99 |
| `oxshelf-lang` | none | — | — | 1.99 |
| `oxshelf-mail` | none | — | — | 1.99 |
| `oxshelf-views` | none | — | — | 1.99 |
<!-- /kit:compatibility -->

<!-- kit:counts -->
801 tests · 35 PHP fixtures · 19 fuzz targets (counted by `kit readme`)
<!-- /kit:counts -->

<!-- kit:related -->
## Related packages

- [`oxblade`](https://github.com/bowerbird-si/oxblade) ([docs](https://oss.bowerbird.si/oxblade/)): blade template engine rendering wiki pages and UI views.
- [`laravel-rust-purifier`](https://github.com/bowerbird-si/laravel-rust-purifier) ([docs](https://oss.bowerbird.si/purifier/)): allow-list HTML sanitization for user-authored wiki pages.
- [`laravel-rust-image`](https://github.com/bowerbird-si/laravel-rust-image) ([docs](https://oss.bowerbird.si/image/)): image resizing, thumbnailing and encoding for wiki uploads.
- [`laravel-rust-markdown`](https://github.com/bowerbird-si/laravel-rust-markdown): markdown rendering with BookStack editor extensions.
- [`laravel-rust-html-to-markdown`](https://github.com/bowerbird-si/laravel-rust-html-to-markdown): HTML-to-Markdown conversion when switching page editors.
- [`laravel-rust-format`](https://github.com/bowerbird-si/laravel-rust-format) ([docs](https://oss.bowerbird.si/format/)): string, number and date formatting helpers across wiki views.
<!-- /kit:related -->

## Contributing

Issues and pull requests are welcome, of any size: bug reports, failing test cases, docs fixes, new
features. Contributions written with AI coding agents are welcome too; please say what you checked. Run
`scripts/kit ci` before opening a pull request, and see [CONTRIBUTING.md](CONTRIBUTING.md). If you aren't
sure, open an issue first.

## Credits

The database baseline and differential oracle come from [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf). See [NOTICE](NOTICE) for its MIT notice.

## Status and licence

<!-- kit:licence -->
Licence: `MIT AND Apache-2.0 AND BSD-3-Clause AND ISC AND OFL-1.1`. The [MIT licence](LICENSE) covers the code.

- `oxshelf`: `MIT AND Apache-2.0 AND BSD-3-Clause AND ISC AND OFL-1.1`. See [NOTICE](https://github.com/bowerbird-si/oxshelf/blob/main/crates/oxshelf/NOTICE) and [LICENSES/](https://github.com/bowerbird-si/oxshelf/tree/main/crates/oxshelf/LICENSES/) for bundled data.
- `oxshelf-cache`: `MIT`.
- `oxshelf-core`: `MIT`.
- `oxshelf-lang`: `MIT`.
- `oxshelf-mail`: `MIT`.
- `oxshelf-views`: `MIT`.
<!-- /kit:licence -->

Community package, not affiliated with Laravel.

Maintenance status: active.
