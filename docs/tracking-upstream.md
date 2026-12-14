# Tracking upstream

Pin, regenerate, and verify BookStack v26.09.3 schemas, 35 permission scenarios, live PHP upgrade rehearsals, and frontend assets.

OxShelf tracks [BookStack](https://github.com/BookStackApp/BookStack) at an exact Git tag and commit so database schemas, authorization matrices, and unmodified frontend assets remain auditable against real PHP execution.

## How BookStack `v26.09.3` is pinned

The upstream pin (`v26.09.3`, commit `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`, PHP `8.4`, `bookstackapp/bookstack 26.09.3`) lives in six checked-in locations:

| File | What it pins |
| --- | --- |
| [`parity.toml`](../parity.toml) | Upstream package, version, commit SHA, digest-pinned `php:8.4-cli-bookworm` environment, regeneration command and outputs, fixture count (`35`), and the granular upstream ability matrix. |
| `crates/oxshelf-core/src/schema.rs` | `BOOKSTACK_TAG` (`v26.09.3`), `BOOKSTACK_COMMIT`, and embedded `01-schema.sql`, `02-seed.sql`, and `bookstack-ledger.txt` (41 tables, 103 migrations). |
| `conformance/bookstack/Dockerfile`, `check-permissions.sh`, & `rehearse-upgrade.sh` | Build and tag the PHP oracle image `oxshelf-bookstack-oracle:<tag>` (verifying `git rev-parse HEAD` matches the pinned SHA). Both `check-permissions.sh` and `rehearse-upgrade.sh` reference that tag — bump it together with `Dockerfile` so `rehearse-upgrade.sh` does not reuse a cached image from an older tag. |
| `conformance/bookstack/regenerate-baseline.sh` | Default `KIT_UPSTREAM_COMMIT` (and `parity.toml` `version` lookup) passed to `capture-baseline.php` and `run-permission-scenarios.php --with-provenance`. |
| `conformance/bookstack/capture-baseline.php` & `run-permission-scenarios.php` | Derive SQL header and JSON `generated_by` provenance from `KIT_UPSTREAM_VERSION` / `KIT_UPSTREAM_COMMIT`, with fallback constants that should track the pinned tag and SHA for standalone runs. |
| `scripts/verify-assets.sh` | Pinned commit used to compare BookStack's export stylesheet (`public/dist/export-styles.css`) and 11 root images byte for byte (and verify OxShelf's bundled frontend attribution inventory is present). |

See [`conformance/README.md`](../conformance/README.md) for the fixture counting rule and [`conformance/bookstack/README.md`](../conformance/bookstack/README.md) for oracle harness details.

## Regenerating baseline fixtures and validating parity

`conformance/bookstack/regenerate-baseline.sh` boots a disposable MariaDB instance inside the pinned PHP 8.4 environment, downloads the pinned BookStack commit, installs Composer dependencies, runs `php artisan migrate --force`, invokes `conformance/bookstack/capture-baseline.php`, and executes `conformance/bookstack/run-permission-scenarios.php --with-provenance` to write all four tracked parity outputs:

- `crates/oxshelf-core/migrations/01-schema.sql`
- `crates/oxshelf-core/migrations/02-seed.sql`
- `crates/oxshelf-core/migrations/bookstack-ledger.txt`
- `conformance/bookstack/permission-scenarios.expected.json` (all 35 PHP-executed permission scenarios with `generated_by` provenance)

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

The deterministic Rust integration suite in `crates/oxshelf/tests/m7_upgrade_rehearsal_mysql.rs` replays this contract in package CI against the MySQL 8.4 service configured in [`kit.toml`](../kit.toml) (and `crates/oxshelf-core/tests/permission_scenarios.rs` verifies all 35 scenarios against `conformance/bookstack/permission-scenarios.expected.json`). Run `conformance/bookstack/rehearse-upgrade.sh mariadb` and `conformance/bookstack/rehearse-upgrade.sh mysql` manually for live two-engine PHP-to-Rust upgrade rehearsals across both MariaDB 10.6 and MySQL 8.0.

## Verifying the BookStack export stylesheet and root images

OxShelf ships BookStack's unmodified export stylesheet and root images inside `crates/oxshelf/public/`. Verify every distributed file byte for byte against a local BookStack Git checkout (requires Git, Node.js 22+, and npm; the upstream checkout is never modified):

```sh
scripts/verify-assets.sh /path/to/BookStack
```

The script archives the pinned commit, runs `npm ci && npm run production` in the temporary checkout, and compares `export-styles.css` and the 11 root images byte for byte.

OxShelf's own v2 frontend bundles (`public/dist/v2.css`, `public/dist/editor.js`, `public/dist/mermaid*.js`, and `public/dist/scalar.*`) are built independently from `frontend/` via `cd frontend && npm ci && npm run build` and attributed in `crates/oxshelf/resources/licenses/editor-dist-js.txt` and `crates/oxshelf/NOTICE`.

## Updating to a newer BookStack release tag

Follow this sequence when advancing OxShelf from `v26.09.3` to a newer BookStack release tag:

1. **Inspect upstream changes:** Diff BookStack between `bf680915b6dbaf93eee5234ec72dc33bc5abafbf` and the target tag commit, checking `database/migrations/`, `app/Permissions/`, `app/Config/`, `resources/views/`, `lang/`, `resources/sass/`, and `routes/`.
2. **Update the upstream pins:** Update the tag and 40-character commit SHA in [`parity.toml`](../parity.toml) (`[upstream]` and `[environment.packages]`), `crates/oxshelf-core/src/schema.rs` (`BOOKSTACK_TAG`, `BOOKSTACK_COMMIT`), `conformance/bookstack/Dockerfile`, the `oracle_image` tag in `conformance/bookstack/check-permissions.sh` and `conformance/bookstack/rehearse-upgrade.sh`, `conformance/bookstack/regenerate-baseline.sh`, the standalone fallback constants in `conformance/bookstack/capture-baseline.php` and `conformance/bookstack/run-permission-scenarios.php`, and `scripts/verify-assets.sh`. (Rebuild any cached `oxshelf-bookstack-oracle:<tag>` Docker image when bumping the tag.)
3. **Regenerate database baseline and permission fixtures:** Run `./scripts/kit parity regenerate` (or `./scripts/kit parity check` once committed) and inspect the diff in `crates/oxshelf-core/migrations/01-schema.sql`, `02-seed.sql`, `bookstack-ledger.txt`, and `conformance/bookstack/permission-scenarios.expected.json`.
4. **Update assets, locales, and views:** Rebuild BookStack’s production assets and copy only `dist/export-styles.css` and the root images, refresh `crates/oxshelf/lang/` JSON catalogs and `crates/oxshelf/resources/views/` `.blade.html` templates where upstream changed, and update `crates/oxshelf/NOTICE` and `crates/oxshelf/LICENSES/` if third-party frontend licenses changed.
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
