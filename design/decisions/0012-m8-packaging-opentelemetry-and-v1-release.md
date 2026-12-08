# 0012. M8 packaging, OpenTelemetry built-in configuration, and v1 release

- **Status:** Accepted
- **Date:** 2026-12-08
- **Linear:** GIN-4913

## Context

OxShelf M0 through M7 deliver full v1 BookStack v26.09.3 parity (web UI, editors, media, search, REST API, webhooks, notifications, exports/imports, visual themes, 53 locales, enterprise SSO/MFA, OAuth 2.1 MCP server, 16 `bookstack:*` CLI commands, `oxshelf:migrate-from-bookstack`, sequential live upgrade rehearsal, 10 parser fuzz targets, and a clean Codex `gpt-6.2-astra` (`xhigh`) security audit).

To ship OxShelf v1 (`v0.1.0`) as a standalone application across `cargo install --locked oxshelf`, attested Linux release archives (`x86_64` and `aarch64`), a multi-platform GHCR OCI image, and `oss.bowerbird.si`, five operational gaps remain:

1. **Kit classification and release pipeline:** `kit.toml` was still pinned to `kit-v0.3.3` with `kind = "original"`. `package-kit` `kit-v0.3.10` provides first-class `kind = "app-port"` support: `parity.toml`, MSRV `cargo install --locked` verification, cross-compiled GNU Linux archives smoke-tested on Ubuntu 24.04 (`amd64` and QEMU `arm64`), multi-platform BuildKit OCI image export, ORAS GHCR push with attestations, `SECURITY.md` supported-version updates, and secondary lockfile (`fuzz/Cargo.lock`) synchronization.
2. **Self-contained single binary:** Previously, `oxshelf` expected `resources/`, `lang/`, and `public/` to sit in the working directory of a source checkout. Installing via `cargo install --locked oxshelf` or running the OCI image against an empty `/data` volume would fail to locate templates, icons, translation catalogs, JS/CSS bundles, or license notices.
3. **Bundled third-party asset licences:** `crates/oxshelf` distributes BookStack's MIT frontend build, Google Material Icons (`Apache-2.0`), `idb-keyval` (`Apache-2.0`), `entities` (`BSD-2-Clause`), and `markdown-it-task-lists` (`ISC`). Cargo metadata, `LICENSES/<SPDX>.txt`, and `NOTICE` must declare these accurately for crates.io and `kit oss-check`.
4. **Built-in OpenTelemetry configuration:** Production operators need standard `OTEL_*` trace export without patching code, while preserving secret redaction, PII-safe HTTP spans, zero outbound network activity when unconfigured, and clean `aarch64` cross-compilation without OpenSSL.
5. **Container and CLI operations:** Release verification defaults to `--version` smoke testing in a networkless read-only container, and minimal non-root containers need a built-in `--healthcheck` without installing `curl`.

## Decision

1. **Upgrade to `kit-v0.3.10` with `kind = "app-port"`:**
   - Set `kind = "app-port"` and `[app] bin = "oxshelf"`, `binaries = true`, `image = true`, `targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]` in `kit.toml`.
   - Maintain `parity.toml` pinning `github.com/BookStackApp/BookStack` `v26.09.3` (`bf680915b6dbaf93eee5234ec72dc33bc5abafbf`) with verified ability rows and tests across M0–M7.
   - Ship a digest-pinned `Dockerfile` based on `ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391` with `ca-certificates` and `tzdata`, non-root `USER 65532:65532`, writable `/data` volume (`WORKDIR /data`, `ENV OXSHELF_LISTEN=0.0.0.0:8080`), `HEALTHCHECK CMD ["/opt/app/oxshelf", "--healthcheck"]`, `ENTRYPOINT ["/opt/app/oxshelf"]`, and `CMD ["serve"]`.

2. **Self-contained single-binary runtime asset bundle (`crates/oxshelf`):**
   - Move `lang/`, `resources/`, and `public/` into `crates/oxshelf/` so `cargo package -p oxshelf` includes all plain-text auditable runtime assets directly in `oxshelf-0.1.0.crate` (~3.1 MiB, well within crates.io's 10 MiB limit) without committing binary archives to Git.
   - Compile a deterministic gzipped binary archive of `lang/`, `resources/`, and `public/` in `crates/oxshelf/build.rs` (pure Rust `flate2`, sorted paths, zero mtime and fixed OS marker, `#![forbid(unsafe_code)]`) into `$OUT_DIR/runtime-assets.bin.gz` and embed it with `include_bytes!`.
   - Introduce `oxshelf::RuntimeAssets`:
     - When `data_dir` already contains `resources/views`, `resources/icons`, `lang`, and `public/dist`, read directly from `data_dir` (zero extraction overhead in checkouts and tests).
     - Otherwise, extract the compiled-in archive once at startup into a process-private `0700` temporary directory (verifying relative paths, no `..`, regular files only, entry count and uncompressed size caps) and keep the guard alive for the lifetime of `Services` / `WebApp`.
     - Keep all operator-owned state (`.env`, `storage/`, `public/uploads/`, `themes/`) under `data_dir` (`OXSHELF_DATA_DIR` or `.`), cleanly separated from read-only built-in assets.
   - Declare `license = "MIT AND Apache-2.0 AND BSD-2-Clause AND ISC"` on `crates/oxshelf`, shipping regular `crates/oxshelf/LICENSES/{Apache-2.0,BSD-2-Clause,ISC}.txt` and `crates/oxshelf/NOTICE` while keeping library crates (`oxshelf-core`, `oxshelf-views`, `oxshelf-lang`, `oxshelf-cache`, `oxshelf-mail`) as `MIT`.

3. **Built-in OpenTelemetry configuration (dogfooding `laravel-rust` `opentelemetry`):**
   - Enable `laravel-rust`'s `opentelemetry` feature (pure Rust `opentelemetry-otlp` over `reqwest` + `rustls`, zero `openssl-sys` or native TLS).
   - Add `OtelConfig` inside `oxshelf-core::config` reading standard `OTEL_SDK_DISABLED`, `OTEL_TRACES_EXPORTER`, `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_TRACES_SAMPLER`, and `OTEL_TRACES_SAMPLER_ARG`:
     - Disabled (zero outbound network traffic) when `OTEL_SDK_DISABLED=true`, `OTEL_TRACES_EXPORTER=none`, or no OTLP endpoint is set.
     - Validates canonical `http://` / `https://` endpoint URLs without embedded credentials, validates sampler names and `[0.0, 1.0]` ratios, and redacts `OTEL_EXPORTER_OTLP_*HEADERS` in `Debug` output.
   - Wire `oxshelf::telemetry::init_telemetry(&config)` through `laravel::Application::init_logging()` to install `tracing_subscriber` + `tracing_log` + OTLP exporter and hold `LogGuard` until graceful `SIGINT`/`SIGTERM` shutdown.
   - Add an HTTP request tracing middleware layer on `web_router` emitting OpenTelemetry server spans (`http.request.method`, `url.path`, `http.response.status_code`) with W3C `traceparent`/`tracestate` context extraction, skipping `<mount>/status` probes and omitting query strings, cookies, authorization headers, and bodies.

4. **CLI operational ergonomics:**
   - Support `--version` / `-V` (prints `oxshelf <version>` and exits `0` with zero filesystem or DB I/O).
   - Support `--healthcheck` (reads `OXSHELF_LISTEN` and `APP_URL` mount path, normalizes wildcard bind addresses `0.0.0.0` / `::` to loopback `127.0.0.1` / `[::1]`, rejects non-loopback targets, performs a bounded 3-second HTTP `GET <mount>/status` check over loopback TCP, and exits `0` on `200 OK` or `1` otherwise).
   - Support `OXSHELF_DATA_DIR` (default `.`) so container and systemd services can locate `.env`, `storage/`, `public/uploads/`, and `themes/` independently of current working directory.

## Consequences

- `cargo install --locked oxshelf`, Linux `x86_64`/`aarch64` release tarballs, and `ghcr.io/bowerbird-si/oxshelf` all run standalone from a single executable with zero missing views, icons, locales, or JS/CSS assets.
- Operators upgrade OxShelf by replacing only the binary or container image tag while mounting a single `/data` volume.
- OpenTelemetry trace export is built in and off by default, requires zero C/OpenSSL dependencies for cross-compilation, redacts export headers, and flushes pending spans on graceful shutdown.
- All 6 workspace crates (`oxshelf-cache`, `oxshelf-mail`, `oxshelf-lang`, `oxshelf-core`, `oxshelf-views`, `oxshelf`) publish cleanly to crates.io via `release.yml` and `kit-v0.3.10`.
