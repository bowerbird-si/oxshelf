# OxShelf M0 specification

OxShelf is a self-hosted knowledge base on Laravel for Rust. M0 boots a new MySQL or MariaDB schema or recognizes a migrated [BookStack v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf) database. It exposes a status endpoint. It does not yet read or write wiki content over HTTP.

## Application boundaries

| Crate | Responsibility | Entry point |
| --- | --- | --- |
| `oxshelf-core` | Map the supported BookStack environment, install and validate the baseline, and read typed rows | `OxShelfConfig::load(".env")`, `schema::migrate`, `Repository::book(42)` |
| `oxshelf-lang` | Resolve JSON translation catalogs with theme and locale fallbacks | `Catalogs::load("lang", None, "en")` |
| `oxshelf-cache` | Store opaque cache and session bytes with Laravel file naming and expiry | `FileCache::new("storage/framework/cache/data")` |
| `oxshelf-mail` | Construct messages and hand them to SMTP, array or logging transports | `MailConfig::from_env` |
| `oxshelf` | Assemble the adapters, migrate the database and serve liveness on Laravel for Rust 0.2 | `oxshelf migrate`, `oxshelf serve` |

Rust edition 2024 and Rust 1.99 are the workspace baseline. The kit still classifies the repository as `original` because its pinned version does not support `app-port`. The external oracle is pinned in the conformance directory.

## Database

The SQL is a snapshot of all 41 active tables after running the pinned source's 103 migration files. The generated DDL preserves column types, defaults, indexes, key order and foreign keys. MySQL omits the legacy literal text defaults that BookStack's non-strict MySQL migrations discard. MariaDB retains them. Text defaults to `utf8mb4_unicode_ci`, with `users.external_auth_id` using `utf8mb4_bin`. The optional literal `DB_TABLE_PREFIX` is validated before entering an identifier and applied to every table and FK constraint. All query values use SQL parameters.

The four entity types are `bookshelf`, `book`, `chapter` and `page`. Numeric IDs can overlap across types. The entity and container lookup keys are respectively `(id, type)` and `(entity_id, entity_type)`. Page data is keyed by `page_id`. Joint permissions use `(role_id, entity_type, entity_id)`. Entity queries exclude soft-deleted rows. Repositories return storage projections and do not implement authority or visibility checks.

A fresh namespace gets the schema, default roles and grants, guest and admin rows, a per-install `instance-id` and the upstream migration ledger. Seed accounts use reserved example addresses and unusable passwords, not BookStack's known defaults. A second boot leaves rows unchanged. An existing namespace must have all 41 tables and the exact migration names. This is a match check, not a drift audit or a cutover. Installation uses an advisory lock because MySQL-family DDL auto-commits. A failed partial installation is rejected on the next boot. Restore the original snapshot or recreate the disposable database to retry.

## Configuration and runtime

Process settings override `.env`. `APP_URL` defaults to `http://localhost`. Its optional path is both the URL generation base and the Laravel route mount. URL helpers take unescaped segments. Dot traversal segments and ambiguous mount patterns are rejected.

The locale defaults to English. Catalogs are loaded once using the JSON formats exported by OxBlade. Each locale checks the theme then the base catalogs, and resolution proceeds from specific locale to parent locale to English. Missing lines return the key. OxBlade supplies the placeholder and pluralization semantics.

The file cache uses SHA-1 key shards, the Laravel expiry header, and atomic replacement. Session filenames use Laravel's 40-character ID format. Writes refresh session lifetime. Values stay opaque, including PHP serialization where the caller supplies it. No shared legacy session or cookie compatibility is implied. Concurrent cache misses may both compute. Use an app-owned filesystem directory and coordinate session GC with writers when needed.

SMTP requires TLS even when the relay does not require credentials. By default, port 465 uses implicit TLS and other ports require STARTTLS. Use `MAIL_ENCRYPTION=smtps` for implicit TLS on any port or `starttls` to explicitly require STARTTLS. The `tls` and `ssl` aliases follow the port-specific defaults. `MAIL_ENCRYPTION=none` is allowed only for unauthenticated relays on `localhost`, `127.0.0.1`, or `::1`. M0 has no remote plaintext override. The application does not send at boot. Logging omits message content and recipient identifiers.

## Deferred work

Migration of old BookStack releases, destructive upgrade or rollback, PHP session invalidation, encrypted MFA conversion, framework-native middleware, storage and uploads, wiki routes, and write-side parity are outside M0. The independent threat model is tracked separately. Cross-application write parity must use cloned databases and upload volumes, never two writers on one mutable dataset.
