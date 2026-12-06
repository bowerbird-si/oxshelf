# oxshelf

<!-- kit:badges -->
[![CI](https://img.shields.io/github/actions/workflow/status/bowerbird-si/oxshelf/ci.yml?branch=main&style=flat&logo=githubactions&logoColor=white&label=CI)](https://github.com/bowerbird-si/oxshelf/actions/workflows/ci.yml) [![status: pre-release](https://img.shields.io/badge/status-pre--release-orange?style=flat)](#status-and-licence) [![docs](https://img.shields.io/badge/docs-guide-blue?style=flat&logo=readthedocs)](docs/index.md) [![MSRV 1.99](https://img.shields.io/badge/MSRV-1.99-blue?style=flat&logo=rust)](#compatibility) [![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue?style=flat)](LICENSE)
<!-- /kit:badges -->

Self-hosted knowledge base and wiki built on Laravel for Rust, porting BookStack.

**Status:** in development, not released yet.

## Quick start

```toml
[dependencies]
oxshelf = { git = "https://github.com/bowerbird-si/oxshelf" }
```

```rust
//! Quick start: the README shows this program, and CI builds and runs it.

fn main() {
    println!("oxshelf {}", oxshelf::version());
}
```

The same program is [`crates/oxshelf/examples/quickstart.rs`](crates/oxshelf/examples/quickstart.rs);
CI builds and runs it.

## Installation and configuration

See the [guide](docs/index.md).

## Compatibility

<!-- kit:compatibility -->
| Crate | Framework | MSRV |
| --- | --- | --- |
| `oxshelf` | none | 1.99 |
<!-- /kit:compatibility -->

<!-- kit:counts -->
1 tests (counted by `kit readme`)
<!-- /kit:counts -->

## Contributing

Issues and pull requests are welcome, of any size: bug reports, failing test cases, docs fixes, new
features. Contributions written with AI coding agents are welcome too; please say what you checked. Run
`scripts/kit ci` before opening a pull request, and see [CONTRIBUTING.md](CONTRIBUTING.md). If you aren't
sure, open an issue first.

## Credits

Built for Rust.

## Status and licence

Maintenance status: active. MIT licensed, see [LICENSE](LICENSE).
