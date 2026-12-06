# 0002. Keep the framework adapters internal

- Date: 2026-12-06
- Status: accepted

## Context

The application needs JSON translation catalogs, file cache and sessions, and SMTP. The matching Laravel for Rust interfaces are still evolving.

## Decision

Keep locale lookup, cache and sessions, and mail in small workspace crates behind application-facing traits. Use OxBlade for catalog parsing, pluralization and template translation. Use Lettre for SMTP. Keep framework integrations at the app boundary. Track framework [translation](https://github.com/laravel/rust-framework/pull/558) and [SMTP](https://github.com/laravel/rust-framework/pull/627) work before replacing the adapters.

## Consequences

The application can replace an adapter without moving wiki or database logic. Cache and session storage deliberately act on opaque bytes. Files by themselves do not establish serialization or cookie compatibility.
