#!/usr/bin/env bash
# Compare real PHP and Rust permissions on disposable, separate databases.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
fixture="$root/conformance/bookstack"
cd "$root"
case "${1:-mariadb}" in
  mysql) db_image=mysql:8.0 ;;
  mariadb) db_image=mariadb:10.6 ;;
  *) echo 'Usage: check-permissions.sh [mysql|mariadb]' >&2; exit 2 ;;
esac
oracle_image=oxshelf-bookstack-oracle:v26.09.3
export CARGO_TARGET_DIR="$HOME/.cache/oxshelf-m1d-target" CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4
docker build --network "${OXSHELF_ORACLE_BUILD_NETWORK:-default}" --tag "$oracle_image" "$fixture" >&2
nice -n 10 cargo build --locked -p oxshelf-core --example permission_scenarios_diff

run="oxshelf-diff-$$"
label="io.bowerbird.oxshelf.fixture=$run"
db="$run-db"
oracle="$run-oracle"
reports=$(mktemp -d "$root/.bookstack-diff.XXXXXXXX")

cleanup() {
  local status=$? containers networks ids failed=0
  trap - EXIT
  trap '' HUP INT TERM
  if containers=$(docker ps -aq --filter "label=$label"); then
    if [[ -n $containers ]]; then
      mapfile -t ids <<< "$containers"
      docker rm -fv "${ids[@]}" >/dev/null || failed=1
    fi
  else
    failed=1
  fi
  if networks=$(docker network ls -q --filter "label=$label"); then
    if [[ -n $networks ]]; then
      mapfile -t ids <<< "$networks"
      docker network rm "${ids[@]}" >/dev/null || failed=1
    fi
  else
    failed=1
  fi
  if containers=$(docker ps -aq --filter "label=$label") &&
     networks=$(docker network ls -q --filter "label=$label") &&
     [[ -z $containers && -z $networks ]]; then
    echo "Cleanup verified for $run (no containers or networks remain)."
  else
    echo "Could not verify cleanup for $run (containers: ${containers:-none}; networks: ${networks:-none})." >&2
    failed=1
  fi
  rm -rf -- "$reports" || failed=1
  if (( failed && status == 0 )); then status=1; fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# The MariaDB entrypoint reads init scripts after switching to its mysql user.
install -m 0644 "$fixture/init.sql" "$reports/init.sql"
docker network create --label "$label" "$run" >/dev/null
docker run --detach --name "$db" --label "$label" --network "$run" --network-alias db \
  --publish 127.0.0.1::3306 --env MYSQL_ROOT_PASSWORD=fixture-root \
  --tmpfs /var/lib/mysql:rw,size=512m \
  --mount "type=bind,source=$reports/init.sql,target=/docker-entrypoint-initdb.d/init.sql,readonly" \
  "$db_image" --character-set-server=utf8mb4 --collation-server=utf8mb4_unicode_ci >/dev/null
deadline=$((SECONDS + 180))
until docker exec --env MYSQL_PWD=fixture-oracle "$db" \
    mysql --protocol=tcp -h127.0.0.1 -uoracle bookstack -e 'SELECT 1' >/dev/null 2>&1; do
  if (( SECONDS >= deadline )) || [[ $(docker inspect --format '{{.State.Running}}' "$db") != true ]]; then
    docker logs "$db" >&2
    echo "Fixture database failed to start." >&2
    exit 1
  fi
  sleep 1
done
# mysql:8.0 also supplies the mysql client. Quote the port and reject non-loopback mappings.
db_endpoint=$(docker port "$db" 3306/tcp)
[[ $db_endpoint =~ ^127\.0\.0\.1:[0-9]+$ ]]
export TEST_MYSQL_URL="mysql://candidate:fixture-candidate@$db_endpoint/oxshelf"
export DB_TABLE_PREFIX=ox_

docker run --detach --name "$oracle" --label "$label" --network "$run" \
  --env APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= \
  --env APP_URL=http://localhost --env CACHE_DRIVER=array --env SESSION_DRIVER=array \
  --env DB_HOST=db --env DB_PORT=3306 --env DB_DATABASE=bookstack \
  --env DB_USERNAME=oracle --env DB_PASSWORD=fixture-oracle \
  --entrypoint sleep "$oracle_image" infinity >/dev/null
docker exec "$oracle" php artisan migrate --force >&2
docker exec "$oracle" php /fixture/run-permission-scenarios.php > "$reports/php.json"
"$CARGO_TARGET_DIR/debug/examples/permission_scenarios_diff" > "$reports/rust.json"

python3 "$fixture/compare-permissions.py" "$reports/php.json" "$reports/rust.json"
docker exec "$oracle" php /fixture/check-schema.php
