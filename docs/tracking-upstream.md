# Tracking upstream

Pin, regenerate, and verify BookStack v26.09.3 schemas, 35 permission scenarios, live PHP upgrade rehearsals, and frontend assets.

OxShelf tracks [BookStack](https://github.com/BookStackApp/BookStack) at an exact Git tag and commit so database schemas, authorization matrices, and unmodified frontend assets remain auditable against real PHP execution.

## How BookStack `v26.09.3` is pinned

The upstream pin (`v26.09.3`, commit `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`, PHP `8.4`, `bookstackapp/bookstack 26.09.3`) lives in five checked-in locations:

| File | What it pins |
| --- | --- |
| [`parity.toml`](../parity.toml) | Upstream package, version, commit SHA, digest-pinned `php:8.4-cli-bookworm` environment, regeneration command, fixture count (`35`), and all 17 ability rows (`16` covered, `1` diverged). |
| `crates/oxshelf-core/src/schema.rs` | `BOOKSTACK_TAG` (`v26.09.3`), `BOOKSTACK_COMMIT`, and embedded `01-schema.sql`, `02-seed.sql`, and `bookstack-ledger.txt` (41 tables, 103 migrations). |
| `conformance/bookstack/Dockerfile` | Builds the PHP oracle image `oxshelf-bookstack-oracle:v26.09.3` and verifies `git rev-parse HEAD` equals `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`. |
| `conformance/bookstack/regenerate-baseline.sh` | Default `KIT_UPSTREAM_COMMIT` used when capturing `01-schema.sql`, `02-seed.sql`, and `bookstack-ledger.txt`. |
| `scripts/verify-assets.sh` | Pinned commit used to compare all 62 TinyMCE files, 7 `public/dist/` bundles, and 11 root images byte for byte. |

See [`conformance/bookstack/README.md`](../conformance/bookstack/README.md) for oracle harness details.

## Regenerating baseline fixtures and validating parity

`conformance/bookstack/regenerate-baseline.sh` boots a disposable MariaDB instance inside the pinned PHP 8.4 environment, downloads the pinned BookStack commit, installs Composer dependencies, runs `php artisan migrate --force`, and invokes `conformance/bookstack/capture-baseline.php` to write:

- `crates/oxshelf-core/migrations/01-schema.sql`
- `crates/oxshelf-core/migrations/02-seed.sql`
- `crates/oxshelf-core/migrations/bookstack-ledger.txt`

The capture script normalizes per-install timestamps, replaces the seed `instance-id`, keeps reserved placeholder addresses, and disables the seeded admin password. Never run `capture-baseline.php` against a real BookStack instance.

Verify the parity contract and regenerate/diff fixtures through the package kit:

```sh
./scripts/kit parity validate
./scripts/kit parity check
```

To compare fresh BookStack and OxShelf schemas side by side using Docker Compose v2:

```sh
conformance/bookstack/check.sh mariadb
conformance/bookstack/check.sh mysql
```

## Running the 35-scenario differential permission suite

`conformance/bookstack/check-permissions.sh` runs all 29 entity-role scenarios and 6 role-content scenarios from BookStack's `tests/Permissions/Scenarios/` against live PHP BookStack (`bookstack` database) and OxShelf Rust (`oxshelf` database with `DB_TABLE_PREFIX=ox_`) in isolated disposable containers, then compares `func_view`, `query_view`, materialized `joint_permissions`, and database schemas:

```sh
conformance/bookstack/check-permissions.sh mariadb
conformance/bookstack/check-permissions.sh mysql
```

On Linux hosts where the default Docker build network cannot reach Debian or GitHub during oracle image creation, set `OXSHELF_ORACLE_BUILD_NETWORK=host` (the running fixture containers still stay on an isolated disposable bridge network and are removed on exit).

## Running the live PHP upgrade rehearsal

`conformance/bookstack/rehearse-upgrade.sh` executes a sequential upgrade rehearsal: it boots real PHP BookStack `v26.09.3`, seeds realistic content (with `DB_TABLE_PREFIX`, overlapping IDs across shelves/books/chapters/pages, non-UTC `APP_TIMEZONE`, `local_secure_restricted` images, `$2y$` passwords, and legacy Laravel-encrypted `mfa_values`), stops PHP BookStack, runs `oxshelf:migrate-from-bookstack --dry-run` and `--apply --rebuild-indexes`, and verifies OxShelf web, legacy MFA one-way rewrite, permissions, search, REST API, and MCP OAuth against the migrated database and shared storage directory:

```sh
conformance/bookstack/rehearse-upgrade.sh mariadb
conformance/bookstack/rehearse-upgrade.sh mysql
```

The deterministic Rust integration suite in `crates/oxshelf/tests/m7_upgrade_rehearsal_mysql.rs` also replays this contract in CI against live MySQL/MariaDB.

## Verifying unmodified frontend and TinyMCE bundles

OxShelf ships BookStack's unmodified frontend JavaScript, CSS, root images, and 62-file TinyMCE bundle inside `crates/oxshelf/public/`. Verify every distributed file byte for byte against a local BookStack Git checkout (requires Git, Node.js 22+, and npm; the upstream checkout is never modified):

```sh
scripts/verify-assets.sh /path/to/BookStack
```

The script archives the pinned commit into a temporary directory, checks the exact file set and contents of all 62 files in `public/libs/tinymce/`, runs `npm ci && npm run production`, and runs `cmp` on `app.js`, `styles.css`, `export-styles.css`, `wysiwyg.js`, `markdown.js`, `code.js`, `legacy-modes.js`, and all 11 root image files.

## Updating to a newer BookStack release tag

Follow this sequence when advancing OxShelf from `v26.09.3` to a newer BookStack release tag:

1. **Inspect upstream changes:** Diff BookStack between `bf680915b6dbaf93eee5234ec72dc33bc5abafbf` and the target tag commit, checking `database/migrations/`, `app/Permissions/`, `app/Config/`, `resources/views/`, `lang/`, `public/libs/tinymce/`, `resources/js/`, `resources/sass/`, and `routes/`.
2. **Update the upstream pins:** Update the tag and 40-character commit SHA in [`parity.toml`](../parity.toml) (`[upstream]` and `[environment.packages]`), `crates/oxshelf-core/src/schema.rs` (`BOOKSTACK_TAG`, `BOOKSTACK_COMMIT`), `conformance/bookstack/Dockerfile`, `conformance/bookstack/regenerate-baseline.sh`, and `scripts/verify-assets.sh`.
3. **Regenerate database baseline files:** Run `./scripts/kit parity check` (or invoke `conformance/bookstack/regenerate-baseline.sh` inside the pinned PHP container) and inspect the diff in `crates/oxshelf-core/migrations/01-schema.sql`, `02-seed.sql`, and `bookstack-ledger.txt`.
4. **Update assets, locales, and views:** Rebuild BookStack's production assets (`npm ci && npm run production`) into `crates/oxshelf/public/`, refresh `crates/oxshelf/lang/` JSON catalogs and `crates/oxshelf/resources/views/` `.blade.html` templates where upstream changed, and update `crates/oxshelf/NOTICE` and `crates/oxshelf/LICENSES/` if third-party frontend licenses changed.
5. **Verify assets byte for byte:** Run `scripts/verify-assets.sh /path/to/BookStack`.
6. **Port behavior changes and update API docs:** Implement any new routes, settings, or permission changes in `oxshelf-core` and `oxshelf`, updating `crates/oxshelf/src/web/api/admin/docs-*.json` and `parity.toml` abilities if needed.
7. **Run all differential and CI checks:**
   ```sh
   conformance/bookstack/check.sh mariadb
   conformance/bookstack/check.sh mysql
   conformance/bookstack/check-permissions.sh mariadb
   conformance/bookstack/check-permissions.sh mysql
   conformance/bookstack/rehearse-upgrade.sh mariadb
   conformance/bookstack/rehearse-upgrade.sh mysql
   ./scripts/kit parity validate
   ./scripts/kit readme
   ./scripts/kit ci
   ```
8. **Update documentation:** Update the pinned upstream version references in `docs/` (`home.toml`, `index.md`, `migrating-from-php.md`, `tracking-upstream.md`), `README.md`, and [`design/SPEC.md`](../design/SPEC.md).
