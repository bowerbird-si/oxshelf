# 0014 — OxShelf v2 multi-database backend, collation invariants, and cutover protocol

Date: 2026-12-10
Status: Accepted
Linear: GIN-4917

## Context

OxShelf v1 (`v0.1.1`) targeted MySQL 8.0+ and MariaDB 10.6+ directly via `sqlx::MySqlPool` to guarantee drop-in compatibility with BookStack v26.09.3. Supporting PostgreSQL (first-class for v2, unlocking native `tsvector`, `JSONB`, and optional `pgvector`) and SQLite (zero-daemon self-hosting) while keeping MySQL/MariaDB upgrades intact requires explicit database dialect, collation, concurrency, and cutover contracts.

## Decision

1. **`DbBackend` abstraction (`crates/oxshelf-core/src/db/`):**
   - Support PostgreSQL (`postgres`), SQLite (`sqlite`), and MySQL/MariaDB (`mysql`) behind a unified `DbPool` / `DbTx` layer in `oxshelf-core` and matching database features on `laravel-rust-mcp-oauth`.
   - Separate exact-byte identity/security comparisons from human-facing slug, title, and search comparisons:
     - **MySQL 8+:** preserve `utf8mb4_0900_bin` (trailing-space-sensitive exact-byte semantics).
     - **MariaDB 10.6+:** preserve `utf8mb4_nopad_bin` (never regress to `PAD SPACE` `utf8mb4_bin`).
     - **PostgreSQL:** `COLLATE "C"` / exact `TEXT` comparison.
     - **SQLite:** `BINARY` collation.
   - Configure SQLite connections with WAL journal mode, `PRAGMA foreign_keys = ON`, `busy_timeout = 5000`, and bounded write serialization/retry so concurrent writers behave deterministically.
2. **Vertical concurrency slice before broad CRUD port:**
   - Before porting repository queries broadly, prove one vertical slice across MySQL 8.4, MariaDB 11.4, PostgreSQL 17 (without optional extensions), and file-backed multi-connection SQLite:
     1. Exact-byte OAuth/auth/media lookup (including trailing-space separation),
     2. Authorized page mutation serialized under the domain lock,
     3. Single-winner OAuth/API token consumption under two concurrent connections,
     4. Single-winner leased job claim (`FOR UPDATE SKIP LOCKED` on MySQL/Postgres; atomic `BEGIN IMMEDIATE` + bounded retry on SQLite) under two concurrent connections.
3. **Physical schema compatibility & `oxshelf_migrations` ledger:**
   - BookStack v26.09.3 MySQL/MariaDB baseline recognition remains unchanged (41 baseline tables, 103 PHP migrations).
   - PostgreSQL and SQLite ship matching v2 baseline DDL plus the unified prefixed `oxshelf_migrations` additive ledger.
   - Never assume a `pages` table; all v2 page extensions anchor on `entity_page_data.page_id`, composite `entities (id, type)`, and `page_revisions.id`.
4. **`oxshelf migrate-db` cutover protocol:**
   - Detect and distinguish a **raw PHP BookStack v26.09.3 source** (no `oxshelf_migrations`) from an **upgraded OxShelf v0.1.1+ source** (existing prefixed `oxshelf_migrations` including the one-time `access-mcp` grant batch) so seeding never overwrites operator grant choices.
   - Require an offline/frozen source (writers and workers stopped; coordinated database, media, and config backup taken), write only into an empty isolated target, and keep the target offline until verification completes.
   - Reject out-of-range unsigned values cleanly during MySQL -> PostgreSQL/SQLite transfer.
   - Reset PostgreSQL sequences for every serial/identity table including empty tables.
   - Verify integrity via deterministic typed digests over authoritative rows (handling keyless tables, NULLs, raw bytes, normalized JSON, and UTC timestamps) plus semantic verification of rebuilt `joint_permissions`, `references`, and `search_terms` (avoiding brittle surrogate-ID or JSON-key-order assumptions).
   - Support clean abort/cleanup on interrupted imports, safe handling of queued deliveries, and documented rollback to the untouched source backup.
5. **Conformance matrix:**
   - Keep the PHP BookStack v26.09.3 differential oracle on MySQL/MariaDB and run the identical 35 normalized permission scenarios against Rust on MySQL 8.4, MariaDB 11.4, PostgreSQL 17 (plain and with optional `pgvector`), and file-backed multi-connection SQLite.

## Consequences

- Operators can start fresh on PostgreSQL or SQLite or migrate cleanly from BookStack/OxShelf v1 MySQL with verified data integrity and zero permission regression.
