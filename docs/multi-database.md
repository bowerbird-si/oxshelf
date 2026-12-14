# Multi-database engines and `migrate-db` cutover

Run OxShelf on PostgreSQL 15+, SQLite 3 (WAL mode), MySQL 8.0+, or MariaDB 10.6+, and migrate live wiki datasets cleanly between any two supported engines with checksum-verified `oxshelf migrate-db`.

## Choosing a database engine

OxShelf maintains one portable schema across all four engines (all 41 BookStack v26.09.3 baseline tables plus OxShelf's additive `oxshelf_*` and `mcp_*` tables):

| Engine | `DB_CONNECTION` | Best fit | Notes |
| --- | --- | --- | --- |
| **PostgreSQL 15+** | `pgsql` / `postgres` / `postgresql` | Production teams, multi-worker deployments, hybrid search | BookStack-compatible `search_terms` lexical ranking and optional automatic `pgvector` mirror table (`oxshelf_page_embeddings_pgv` via `CREATE EXTENSION vector`). |
| **SQLite 3** | `sqlite` | Single-node self-hosting, personal/small-team wikis, zero external DB daemon | Local filesystem file (no `:memory:` for `serve`); WAL mode, `STRICT` tables, foreign keys enabled, single-writer serialized cleanly. |
| **MySQL 8.0+** | `mysql` | Existing BookStack deployments and MySQL infrastructure | Requires `utf8mb4_0900_bin` collation and `utf8mb4_unicode_ci` database default. Supports in-place upgrade from BookStack v26.09.3. |
| **MariaDB 10.6+** | `mariadb` | Existing BookStack deployments and MariaDB infrastructure | Requires `utf8mb4_nopad_bin` collation and `utf8mb4_unicode_ci` database default. Supports in-place upgrade from BookStack v26.09.3. |

## Engine `.env` examples

### SQLite (single binary, zero external database)

```dotenv
APP_ENV=local
APP_URL=http://127.0.0.1:8080
APP_KEY=base64:<32-byte-base64-key>

DB_CONNECTION=sqlite
DB_DATABASE=/srv/oxshelf/oxshelf.sqlite
```

Keep `DB_DATABASE` on a **local POSIX filesystem** (never NFS/SMB, where SQLite file locking is unreliable), owned by the OxShelf service user with no symlinks in the path. SQLite runs best with a **single** `oxshelf serve` process.

### PostgreSQL (with optional `pgvector` and verified TLS)

```dotenv
APP_ENV=production
APP_URL=https://wiki.example.test
APP_KEY=base64:<32-byte-base64-key>

DB_CONNECTION=pgsql
DB_HOST=pg.internal
DB_PORT=5432
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_PASSWORD=<strong-password>
DB_SSL_MODE=verify_identity
DB_SSL_CA=/srv/oxshelf/pg-ca.pem
```

To enable native `pgvector` acceleration for optional hybrid search, run `CREATE EXTENSION IF NOT EXISTS vector;` as a superuser on the target database before `oxshelf migrate` (see [Hybrid search and near-duplicates](hybrid-search.md)).

### MySQL 8.0+ / MariaDB 10.6+

```dotenv
APP_ENV=production
APP_URL=https://wiki.example.test
APP_KEY=base64:<32-byte-base64-key>

DB_CONNECTION=mysql   # or mariadb
DB_HOST=db.internal
DB_PORT=3306
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_PASSWORD=<strong-password>
DB_SSL_MODE=verify_identity
DB_SSL_CA=/srv/oxshelf/db-ca.pem
```

## Offline cross-engine cutover (`oxshelf migrate-db`)

`oxshelf migrate-db` copies an offline **BookStack v26.09.3** or **OxShelf** database (including v0.1.x, v0.2.x, and all intermediate schema waves) into an empty target database or isolated table prefix on MySQL, MariaDB, PostgreSQL, or file-backed SQLite.

`migrate-db` takes explicit URLs and prefixes and does **not** read the server's `.env` file (except that `--app-url` falls back to the `APP_URL` environment variable if omitted). It does not copy files (`storage/`, `public/uploads/`, `themes/`) or rewrite `.env`.

### Step-by-step cutover runbook

1. **Quiesce and back up:** Drain pending webhooks/notifications in `jobs`, stop all web processes, workers, and cron/systemd timers on both source and target, and take a coordinated backup of the source database, `storage/`, `public/uploads/`, `themes/`, and `.env` (including `APP_KEY`).
2. **Provision an empty target:** Create a blank PostgreSQL database (or empty schema), MySQL/MariaDB database (`utf8mb4` / `utf8mb4_unicode_ci`), or non-existent SQLite file path on local storage.
3. **Copy and verify in one pass:**

   MySQL/MariaDB to PostgreSQL (omit `--from-prefix` / `--to-prefix` when tables are unprefixed; pass them only for non-empty prefixes):

   ```sh
   oxshelf migrate-db \
     --from="mysql://bookstack:<pw>@127.0.0.1:3306/bookstack" \
     --to="postgres://oxshelf:<pw>@127.0.0.1:5432/oxshelf?sslmode=verify-full&sslrootcert=/srv/oxshelf/pg-ca.pem" \
     --app-url="https://wiki.example.test/kb" \
     --confirm-offline-source \
     --verify
   ```

   MySQL/MariaDB to a new file-backed SQLite target (pass `?mode=rwc` so SQLite creates the file):

   ```sh
   oxshelf migrate-db \
     --from="mysql://bookstack:<pw>@127.0.0.1:3306/bookstack" \
     --to="sqlite:///srv/oxshelf/oxshelf.sqlite?mode=rwc" \
     --app-url="https://wiki.example.test/kb" \
     --confirm-offline-source \
     --verify
   ```
   What `--confirm-offline-source --verify` enforces:
   - Requires the target namespace to be completely empty and creates a temporary ownership marker table (`oxshelf_cutover_in_progress_v1`) while copying.
   - Refuses to proceed if non-empty in-flight `jobs` rows remain or if the source mutates while copying (`source-not-quiesced`).
   - Rebuilds derived `joint_permissions`, `references`, `search_terms`, and PostgreSQL `pgvector` mirrors on the target.
   - Verifies exact row-level cryptographic fingerprints across every authoritative table, semantic equality on rebuilt indexes, complete `oxshelf_migrations` ledger entries, and expected initial emptiness of newly introduced additive tables when upgrading from BookStack or earlier OxShelf releases.
   - Removes the ownership marker only after verification succeeds.
4. **Optional standalone verification:** Re-compare any two offline databases without modifying either one:
   ```sh
   oxshelf migrate-db \
     --from="mysql://..." \
     --to="postgres://..." \
     --app-url="https://wiki.example.test/kb" \
     --verify-only
   ```
5. **Switch configuration and boot:** Update `DB_CONNECTION`, `DB_HOST`/`DB_PORT`/`DB_DATABASE`/`DB_USERNAME`/`DB_PASSWORD` (keep `APP_KEY`, `APP_URL`, `APP_TIMEZONE`, and `DB_TABLE_PREFIX` matching `--to-prefix`), verify `storage/` and `public/uploads/` are in place, start `oxshelf serve`, and probe `GET <mount>/status`.

### Recovering an interrupted import (`--abort-cleanup`)

If `migrate-db` is interrupted mid-copy (for example by power loss or `SIGKILL`), the target retains the `oxshelf_cutover_in_progress_v1` marker and refuses subsequent `--verify-only` or `--confirm-offline-source` runs until cleaned up:

```sh
oxshelf migrate-db --to="postgres://..." --abort-cleanup
```
(Add `--to-prefix="<prefix>"` only if the interrupted target used a non-empty `DB_TABLE_PREFIX`.)

`--abort-cleanup` removes **only** OxShelf tables belonging to a marked, unfinished target namespace, leaving unrelated tables untouched.

### Rollback

Because `oxshelf migrate-db` never writes to the source database, rolling back before accepting traffic on the new engine simply means restarting the original application against the untouched source database and backup snapshot. Once users write new edits on the new engine, roll back only by restoring the coordinated Step 1 backup (which discards post-cutover edits).

## Next

- [Getting started](getting-started.md) — first boot on SQLite, PostgreSQL, MySQL, or MariaDB.
- [Migrating from PHP](migrating-from-php.md) — BookStack v26.09.3 prerequisites, MFA upgrade, and PHP parity differences.
- [Troubleshooting](troubleshooting.md) — resolving collation, lock, or interrupted-import errors.
