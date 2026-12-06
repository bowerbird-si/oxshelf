#!/usr/bin/env bash
# Disposable fixtures only. The PHP oracle and Rust candidate never share a schema.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
case "${1:-mysql}" in
  mysql) export OXSHELF_FIXTURE_DB_IMAGE=mysql:8.0 ;;
  mariadb) export OXSHELF_FIXTURE_DB_IMAGE=mariadb:10.6 ;;
  *) echo 'Usage: check.sh [mysql|mariadb]' >&2; exit 2 ;;
esac
compose=(docker compose --project-name "oxshelf-m0-$$" -f conformance/bookstack/compose.yml)
cleanup() {
  if [[ -n ${candidate_pid:-} ]]; then
    kill "$candidate_pid" 2>/dev/null || true
    wait "$candidate_pid" 2>/dev/null || true
  fi
  "${compose[@]}" down -v
}
trap cleanup EXIT

export CARGO_TARGET_DIR="$HOME/.cache/oxshelf-target" CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4
nice -n 10 cargo build --locked -p oxshelf
"${compose[@]}" up -d --build
bookstack_host=$("${compose[@]}" port bookstack 8080)
database_host=$("${compose[@]}" port db 3306)
# Use an unused loopback port if the default is already allocated.
export OXSHELF_LISTEN="127.0.0.1:${OXSHELF_FIXTURE_PORT:-18083}"
export APP_URL="http://$OXSHELF_LISTEN/wiki" MAIL_DRIVER=array
export DB_HOST=127.0.0.1 DB_PORT="${database_host##*:}" DB_DATABASE=oxshelf
export DB_USERNAME=candidate DB_PASSWORD=fixture-candidate DB_TABLE_PREFIX=ox_
"$CARGO_TARGET_DIR/debug/oxshelf" migrate
"$CARGO_TARGET_DIR/debug/oxshelf" serve &
candidate_pid=$!

# M0 compares HTTP success only. BookStack's status payload probes more services.
oracle_status=$(curl --fail --silent --show-error --output /dev/null --write-out '%{http_code}' \
  --retry 60 --retry-all-errors --retry-delay 2 "http://$bookstack_host/status")
test "$oracle_status" = 200
candidate_status=$(curl --fail --silent --show-error --output /dev/null --write-out '%{http_code}' \
  --retry 5 --retry-connrefused "http://$OXSHELF_LISTEN/wiki/status")
test "$candidate_status" = 200
"${compose[@]}" exec -T bookstack php /fixture/check-schema.php
echo 'Both status endpoints responded successfully.'
