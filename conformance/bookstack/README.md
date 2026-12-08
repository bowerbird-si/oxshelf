# BookStack differential harness

The oracle is BookStack [v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf), commit `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`. The image build verifies the tag resolves to that exact commit and installs the pinned Composer dependencies.

From the workspace, run either supported database fixture with Docker Compose v2:

```sh
conformance/bookstack/check.sh mysql
conformance/bookstack/check.sh mariadb
```

The script uses MySQL 8.0 or MariaDB 10.6. It starts BookStack and the OxShelf binary side by side, with separate databases and separate application accounts. It compares columns, the shape and order of table keys, foreign keys and collations. It also checks for success from both status endpoints. BookStack's JSON status probes and OxShelf's liveness response are not asserted equal. Fixture ports are loopback-only. Python 3 selects an unused OxShelf port unless you set `OXSHELF_FIXTURE_PORT`. The script tears down its containers and volumes on exit.

## Permission scenarios

Run the live differential check from the workspace with the Docker CLI, Python 3, and the workspace Rust toolchain. Docker Compose is not needed.

```sh
conformance/bookstack/check-permissions.sh mariadb
# Or use MySQL 8.0:
conformance/bookstack/check-permissions.sh mysql
```

If the Docker build network cannot reach Debian or GitHub, set `OXSHELF_ORACLE_BUILD_NETWORK=host` on Linux. This affects the image build only. The running fixtures still use a disposable bridge.

The check runs the 29 entity-role and 6 role-content test methods from BookStack's pinned `tests/Permissions/Scenarios/`. It requires each application's direct and SQL visibility checks to agree with the upstream assertion, and compares the materialized `joint_permissions` status and owner presence for every role on the page. It also checks that the database schemas match.

BookStack rolls back each scenario in the unprefixed `bookstack` database. OxShelf reinstalls its `ox_` baseline between scenarios in the separate `oxshelf` database. Neither application account can write to the other's database. The script removes its containers, anonymous volumes, and bridge network on exit, including when a check fails.

## Regenerating the baseline

Boot the pinned oracle in a fresh MariaDB fixture database and let `php artisan migrate --force` finish. Run `capture-baseline.php` in the same PHP environment with the fixture's `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD`. Its single argument is the output directory. Review the resulting files before copying them into `crates/oxshelf-core/migrations/`. Never run it against a real instance because it captures seed rows. The capture replaces per-install timestamps and the instance ID uses reserved example addresses, and disables the default password. The upstream tag has 103 migration files.

For a faster check, point `TEST_MYSQL_URL` at a disposable database with schema write access and run `cargo test -p oxshelf-core --test mysql`. The test uses a unique table prefix, exercises boot and repositories, then removes its tables.

The Compose check covers fresh schema and status only. For future write scenarios involving uploads, keep a separate synthetic upload snapshot for each side. Run one-way upgrade rehearsals separately. Never let both applications write to the same database or upload volume.

## Web, route, and UI parity audit

`routes.expected.json` records all 343 upstream BookStack `v26.09.3` routes (260 web, 83 API). `audit-parity.py` checks static source/view/translation/settings/asset/route invariants (`--static`), live HTTP rendering invariants (`--live`), and live side-by-side differential parity against the pinned BookStack oracle (`--live` + `--oracle` + `--discover`).

```sh
# Fast offline static & unit checks (also run automatically by `cargo test --workspace`)
conformance/bookstack/check-parity.sh static

# Full live side-by-side BookStack v26.09.3 oracle diff against identical seeded fixtures
conformance/bookstack/check-parity.sh all
```
