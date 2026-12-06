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
candidate_log=$(mktemp)
cleanup() {
  if [[ -n ${candidate_pid:-} ]]; then
    kill "$candidate_pid" 2>/dev/null || true
    wait "$candidate_pid" 2>/dev/null || true
  fi
  rm -f "$candidate_log"
  "${compose[@]}" down -v
}
trap cleanup EXIT

export CARGO_TARGET_DIR="$HOME/.cache/oxshelf-target" CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4
nice -n 10 cargo build --locked -p oxshelf
"${compose[@]}" up -d --build
bookstack_host=$("${compose[@]}" port bookstack 8080)
database_host=$("${compose[@]}" port db 3306)
candidate_port=${OXSHELF_FIXTURE_PORT:-}
if [[ -z $candidate_port ]]; then
  candidate_port=$(python3 - <<'PY'
import socket

with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
)
fi
export OXSHELF_LISTEN="127.0.0.1:$candidate_port"
export APP_URL="http://$OXSHELF_LISTEN/wiki" MAIL_DRIVER=array
export DB_HOST=127.0.0.1 DB_PORT="${database_host##*:}" DB_DATABASE=oxshelf
export DB_USERNAME=candidate DB_PASSWORD=fixture-candidate DB_TABLE_PREFIX=ox_
"$CARGO_TARGET_DIR/debug/oxshelf" migrate
"$CARGO_TARGET_DIR/debug/oxshelf" serve >"$candidate_log" 2>&1 &
candidate_pid=$!

candidate_failed() {
  echo 'OxShelf did not bind the fixture listener or exited during the status check.' >&2
  cat "$candidate_log" >&2
  exit 1
}

# Allocation and bind are separate. Require confirmation from this child
# before probing, even if another server has started listening on the port.
deadline=$((SECONDS + 30))
until grep -Fxq "OxShelf listening on $OXSHELF_LISTEN" "$candidate_log"; do
  kill -0 "$candidate_pid" 2>/dev/null && (( SECONDS < deadline )) || candidate_failed
  sleep 0.1
done

# M0 compares HTTP success only. BookStack's status payload probes more services.
oracle_status=$(curl --fail --silent --show-error --output /dev/null --write-out '%{http_code}' \
  --retry 60 --retry-all-errors --retry-delay 2 "http://$bookstack_host/status")
test "$oracle_status" = 200
candidate_status=$(curl --fail --silent --show-error --output /dev/null --write-out '%{http_code}' \
  --retry 5 --retry-connrefused "http://$OXSHELF_LISTEN/wiki/status")
kill -0 "$candidate_pid" 2>/dev/null || candidate_failed
test "$candidate_status" = 200
"${compose[@]}" exec -T bookstack php /fixture/check-schema.php
echo 'Both status endpoints responded successfully.'
