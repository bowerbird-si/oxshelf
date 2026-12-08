# oxshelf

<!-- kit:badges -->
[![CI](https://img.shields.io/github/actions/workflow/status/bowerbird-si/oxshelf/ci.yml?branch=main&style=flat&logo=githubactions&logoColor=white&label=CI)](https://github.com/bowerbird-si/oxshelf/actions/workflows/ci.yml) [![status: pre-release](https://img.shields.io/badge/status-pre--release-orange?style=flat)](#status-and-licence) [![docs](https://img.shields.io/badge/docs-guide-blue?style=flat&logo=readthedocs)](docs/index.md) [![MSRV 1.99](https://img.shields.io/badge/MSRV-1.99-blue?style=flat&logo=rust)](#compatibility) [![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue?style=flat)](LICENSE)
<!-- /kit:badges -->

Self-hosted knowledge base and wiki built on Laravel for Rust, porting BookStack.

**Status:** in development, not released yet.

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
From a checkout with the database configured, run `cargo run -p oxshelf -- serve` to install or
recognize the baseline and serve the wiki under the path in `APP_URL`. The web app includes
standard account login, content editing, permissions, and administration. The REST API covers
content, collaboration, search, and administration. The audit log is available in the web UI and
REST API. Webhooks and watch and mention notifications are delivered through a database queue.
HTML, PDF, Markdown, plaintext, and portable ZIP exports are available through the web app and REST API.
Portable ZIP import and visual page revision diffs are also available. The web app includes 53
locales, the Visual Theme System, and configurable ViewBlocks. Run `theme-migrate --preflight`
to check a theme before migrating it.

## Installation and configuration

See the [guide](docs/index.md).

## Compatibility

<!-- kit:compatibility -->
| Crate | Framework | MSRV |
| --- | --- | --- |
| `oxshelf` | `laravel-rust` 0.2 | 1.99 |
| `oxshelf-cache` | none | 1.99 |
| `oxshelf-core` | none | 1.99 |
| `oxshelf-lang` | none | 1.99 |
| `oxshelf-mail` | none | 1.99 |
| `oxshelf-views` | none | 1.99 |
<!-- /kit:compatibility -->

<!-- kit:counts -->
458 tests · 10 fuzz targets (counted by `kit readme`)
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

Community package, not affiliated with Laravel.

Maintenance status: active. MIT licensed, see [LICENSE](LICENSE).
