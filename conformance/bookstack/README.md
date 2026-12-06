# BookStack differential harness

The oracle is BookStack [v26.09.3](https://github.com/BookStackApp/BookStack/tree/bf680915b6dbaf93eee5234ec72dc33bc5abafbf), commit `bf680915b6dbaf93eee5234ec72dc33bc5abafbf`. The image build verifies the tag resolves to that exact commit and installs the pinned Composer dependencies.

From the workspace, run either supported database fixture with Docker Compose v2:

```sh
conformance/bookstack/check.sh mysql
conformance/bookstack/check.sh mariadb
```

The script uses MySQL 8.0 or MariaDB 10.6. It starts BookStack and the OxShelf binary side by side, with separate databases and separate application accounts. It compares columns, the shape and order of table keys, foreign keys and collations. It also checks for success from both status endpoints. BookStack's JSON status probes and OxShelf's liveness response are not asserted equal. Fixture ports are loopback-only. Python 3 selects an unused OxShelf port unless you set `OXSHELF_FIXTURE_PORT`. The script tears down its containers and volumes on exit.

## Regenerating the baseline

Boot the pinned oracle in a fresh MariaDB fixture database and let `php artisan migrate --force` finish. Run `capture-baseline.php` in the same PHP environment with the fixture's `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD`. Its single argument is the output directory. Review the resulting files before copying them into `crates/oxshelf-core/migrations/`. Never run it against a real instance because it captures seed rows. The capture replaces per-install timestamps and the instance ID uses reserved example addresses, and disables the default password. The upstream tag has 103 migration files.

For a faster check, point `TEST_MYSQL_URL` at a disposable database with schema write access and run `cargo test -p oxshelf-core --test mysql`. The test uses a unique table prefix, exercises boot and repositories, then removes its tables.

This harness covers fresh schema and status only. When write parity is added, clone a pinned synthetic DB and upload snapshot for each side before executing the same scenario. Run one-way upgrade rehearsals separately. Never let both applications write to the same database or upload volume.
