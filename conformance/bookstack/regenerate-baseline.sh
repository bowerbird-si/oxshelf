#!/usr/bin/env sh
# Regenerate the BookStack v26.09.3 baseline SQL schema, seed data, and migration ledger
# inside the pinned PHP environment using a disposable MariaDB instance.
set -eu

dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$dir/../.." && pwd)
upstream_repo=${KIT_UPSTREAM_REPOSITORY:-github.com/BookStackApp/BookStack}
upstream_commit=${KIT_UPSTREAM_COMMIT:-bf680915b6dbaf93eee5234ec72dc33bc5abafbf}
upstream_version=${KIT_UPSTREAM_VERSION:-$(php -r '
$text = @file_get_contents($argv[1]);
if ($text !== false && preg_match("/^\\[upstream\\].*?^version\\s*=\\s*\"([^\"]+)\"/ms", $text, $m)) {
    echo $m[1];
} else {
    echo "v26.09.3";
}
' "$root/parity.toml")}
scratch=$(mktemp -d)
chmod 755 "$scratch"
db_pid=""

cleanup() {
    if [ -n "$db_pid" ]; then
        kill "$db_pid" 2>/dev/null || true
        wait "$db_pid" 2>/dev/null || true
    fi
    rm -rf "$scratch"
}
trap cleanup EXIT

datadir="$scratch/mariadb-data"
rundir="$scratch/mariadb-run"
mkdir -p "$datadir" "$rundir"
if id mysql >/dev/null 2>&1; then
    chown -R mysql:mysql "$datadir" "$rundir"
    db_user_arg="--user=mysql"
else
    db_user_arg=""
fi

port=$(php -r '$s = stream_socket_server("tcp://127.0.0.1:0"); $addr = stream_socket_get_name($s, false); fclose($s); echo parse_url("tcp://" . $addr, PHP_URL_PORT);')

if command -v mariadb-install-db >/dev/null 2>&1; then
    install_db="mariadb-install-db"
else
    install_db="mysql_install_db"
fi
if command -v mariadbd >/dev/null 2>&1; then
    server_bin="mariadbd"
else
    server_bin="mysqld"
fi
if command -v mariadb >/dev/null 2>&1; then
    client_bin="mariadb"
else
    client_bin="mysql"
fi

# shellcheck disable=SC2086
if ! "$install_db" $db_user_arg --datadir="$datadir" --auth-root-authentication-method=normal >"$scratch/install-db.log" 2>&1; then
    cat "$scratch/install-db.log" >&2
    exit 1
fi

# shellcheck disable=SC2086
"$server_bin" $db_user_arg \
    --datadir="$datadir" \
    --socket="$rundir/mysqld.sock" \
    --pid-file="$rundir/mysqld.pid" \
    --bind-address=127.0.0.1 \
    --port="$port" \
    --character-set-server=utf8mb4 \
    --collation-server=utf8mb4_unicode_ci \
    >"$scratch/mariadb.log" 2>&1 &
db_pid=$!

ready=0
i=0
while [ "$i" -lt 60 ]; do
    if "$client_bin" --socket="$rundir/mysqld.sock" -u root -e "SELECT 1" >/dev/null 2>&1; then
        ready=1
        break
    fi
    if ! kill -0 "$db_pid" 2>/dev/null; then
        cat "$scratch/mariadb.log" >&2
        exit 1
    fi
    sleep 0.5
    i=$((i + 1))
done
if [ "$ready" -ne 1 ]; then
    cat "$scratch/mariadb.log" >&2
    echo "Timed out waiting for disposable MariaDB instance." >&2
    exit 1
fi

"$client_bin" --socket="$rundir/mysqld.sock" -u root <<'SQL'
CREATE DATABASE bookstack CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'oracle'@'127.0.0.1' IDENTIFIED BY 'fixture-oracle';
GRANT ALL PRIVILEGES ON bookstack.* TO 'oracle'@'127.0.0.1';
FLUSH PRIVILEGES;
SQL

bookstack_dir="$scratch/bookstack"
mkdir -p "$bookstack_dir"
curl -fsSL "https://codeload.github.com/BookStackApp/BookStack/tar.gz/$upstream_commit" \
    -o "$scratch/bookstack.tar.gz"
tar -xzf "$scratch/bookstack.tar.gz" --strip-components=1 -C "$bookstack_dir"

(
    cd "$bookstack_dir"
    # Codeberg's Forgejo archive API intermittently times out on ZIP downloads while
    # smart-HTTP git clone of the exact composer.lock commit succeeds reliably.
    composer_home="$scratch/composer-home"
    mkdir -p "$composer_home"
    printf '{"config":{"preferred-install":{"ssddanbrown/htmldiff":"source","*":"dist"}}}\n' \
        >"$composer_home/config.json"
    attempt=1
    while :; do
        if COMPOSER_ALLOW_SUPERUSER=1 COMPOSER_HOME="$composer_home" composer install \
            --no-dev --no-interaction --no-scripts \
            --ignore-platform-req=ext-gd --ignore-platform-req=ext-zip >/dev/null; then
            break
        fi
        if [ "$attempt" -ge 3 ]; then
            echo "composer install failed after 3 attempts" >&2
            exit 1
        fi
        attempt=$((attempt + 1))
        sleep 2
    done
    APP_ENV=testing \
    APP_DEBUG=false \
    APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= \
    APP_URL=http://localhost \
    DB_HOST=127.0.0.1 \
    DB_PORT="$port" \
    DB_DATABASE=bookstack \
    DB_USERNAME=oracle \
    DB_PASSWORD=fixture-oracle \
    php artisan migrate --force >/dev/null
)

KIT_UPSTREAM_REPOSITORY="$upstream_repo" \
KIT_UPSTREAM_VERSION="$upstream_version" \
KIT_UPSTREAM_COMMIT="$upstream_commit" \
DB_HOST=127.0.0.1 \
DB_PORT="$port" \
DB_DATABASE=bookstack \
DB_USERNAME=oracle \
DB_PASSWORD=fixture-oracle \
php "$dir/capture-baseline.php" "$root/crates/oxshelf-core/migrations"

BOOKSTACK_DIR="$bookstack_dir" \
KIT_UPSTREAM_REPOSITORY="$upstream_repo" \
KIT_UPSTREAM_VERSION="$upstream_version" \
KIT_UPSTREAM_COMMIT="$upstream_commit" \
APP_ENV=testing \
APP_DEBUG=false \
APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= \
APP_URL=http://localhost \
CACHE_DRIVER=array \
SESSION_DRIVER=array \
DB_HOST=127.0.0.1 \
DB_PORT="$port" \
DB_DATABASE=bookstack \
DB_USERNAME=oracle \
DB_PASSWORD=fixture-oracle \
php "$dir/run-permission-scenarios.php" --with-provenance \
    > "$root/conformance/bookstack/permission-scenarios.expected.json"
