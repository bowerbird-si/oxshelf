# Getting started

Run OxShelf's foundation against a disposable MySQL or MariaDB database and check its status endpoint.

Create a database and give the application account access to it. In the checkout, add a `.env` file with your test database settings.

```dotenv
APP_ENV=local
APP_URL=http://127.0.0.1:8080/wiki
DB_HOST=127.0.0.1
DB_PORT=3306
DB_DATABASE=oxshelf
DB_USERNAME=oxshelf
DB_TABLE_PREFIX=wiki_
MAIL_DRIVER=array
```

When MCP is enabled, use HTTPS outside the `local` and `testing` environments. An unset or blank `APP_ENV` defaults to `production`.

Supply `DB_PASSWORD` through the process environment or private `.env`. Process variables take precedence.

```sh
cargo run -p oxshelf -- migrate
cargo run -p oxshelf -- serve
curl --fail http://127.0.0.1:8080/wiki/status
```

`serve` also runs the baseline check before listening. The listen address defaults to `127.0.0.1:8080`. Set `OXSHELF_LISTEN` to change it. `/status` checks liveness after boot. It does not check the database on each request.

For an existing BookStack v26.09.3 database, use a copy and keep its existing `DB_TABLE_PREFIX`. The baseline recognizes the upstream migration ledger and does not change existing rows. It is not an upgrade tool for other BookStack versions. If a fresh install stops before it commits the seed data, start again with an empty disposable database.

Translated JSON catalogs go under `lang`. Select the default locale with `APP_LANG` and a theme with `APP_THEME`. File cache and sessions default to `storage/framework/cache/data` and `storage/framework/sessions`. Set `SESSION_LIFETIME` in minutes. The SMTP adapter accepts both BookStack's `MAIL_DRIVER` and `MAIL_FROM` and Laravel's `MAIL_MAILER` and `MAIL_FROM_ADDRESS`. Use the array mail transport when testing without a relay.

OxShelf M0 does not serve wiki content, implement login or perform a production migration.
