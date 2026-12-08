#!/usr/bin/env bash
# End-to-end BookStack v26.09.3 parity audit: static checks, unit tests, and
# live side-by-side differential comparison against the pinned BookStack oracle.
# Never shares a database or upload volume between BookStack and OxShelf.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

mode="${1:-all}"
if [[ "$mode" != "static" && "$mode" != "all" ]]; then
  echo 'Usage: check-parity.sh [static|all]' >&2
  exit 2
fi

python3 -B conformance/bookstack/test_audit_parity.py
python3 -B conformance/bookstack/audit-parity.py --static --repo "$root"

if [[ "$mode" == "static" ]]; then
  exit 0
fi

db_name="oxshelf-parity-db-$$"
bs_name="oxshelf-parity-bs-$$"
tmp_dir=$(mktemp -d)
ox_pid=""

cleanup() {
  if [[ -n "$ox_pid" ]]; then
    kill "$ox_pid" 2>/dev/null || true
    wait "$ox_pid" 2>/dev/null || true
  fi
  docker rm -f "$bs_name" "$db_name" >/dev/null 2>&1 || true
  rm -rf "$tmp_dir"
}
trap cleanup EXIT

pick_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

db_port=$(pick_port)
bs_port=$(pick_port)
ox_port=$(pick_port)

ox_bin="${OXSHELF_BIN:-}"
if [[ -z "$ox_bin" ]]; then
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/oxshelf-target}"
  nice -n 10 cargo build -j 6 --locked -p oxshelf
  ox_bin="$CARGO_TARGET_DIR/debug/oxshelf"
fi

if ! docker image inspect oxshelf-bookstack-oracle:v26.09.3 >/dev/null 2>&1; then
  docker build -t oxshelf-bookstack-oracle:v26.09.3 conformance/bookstack
fi

docker run -d --name "$db_name" --network host --tmpfs /var/lib/mysql:rw,size=512m \
  -e MARIADB_ROOT_PASSWORD=rootpw \
  mariadb:10.6 \
  --port="$db_port" --bind-address=127.0.0.1 --skip-name-resolve \
  --innodb-flush-log-at-trx-commit=0 --skip-log-bin \
  --character-set-server=utf8mb4 --collation-server=utf8mb4_unicode_ci >/dev/null

python3 - "$db_port" <<'PY'
import socket, sys, time
port = int(sys.argv[1])
for _ in range(60):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=1) as sock:
            sock.settimeout(2)
            if b"MariaDB" in sock.recv(64):
                raise SystemExit(0)
    except OSError:
        time.sleep(0.5)
raise SystemExit("MariaDB fixture did not start in time")
PY

docker exec "$db_name" mariadb -uroot -prootpw -e "
  CREATE DATABASE bookstack CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
  CREATE DATABASE oxshelf CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
  CREATE USER 'bs'@'127.0.0.1' IDENTIFIED BY 'bspw';
  CREATE USER 'ox'@'127.0.0.1' IDENTIFIED BY 'oxpw';
  GRANT ALL PRIVILEGES ON bookstack.* TO 'bs'@'127.0.0.1';
  GRANT ALL PRIVILEGES ON oxshelf.* TO 'ox'@'127.0.0.1';
  FLUSH PRIVILEGES;
"

docker run -d --name "$bs_name" --network host \
  -e APP_URL="http://127.0.0.1:$bs_port" \
  -e APP_KEY="base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" \
  -e DB_HOST=127.0.0.1 -e DB_PORT="$db_port" -e DB_DATABASE=bookstack \
  -e DB_USERNAME=bs -e DB_PASSWORD=bspw \
  -e MAIL_DRIVER=array -e CACHE_DRIVER=array -e SESSION_DRIVER=file \
  oxshelf-bookstack-oracle:v26.09.3 \
  bash -c "php artisan migrate --force && php -S 127.0.0.1:$bs_port -t public" >/dev/null

curl --fail --silent --show-error --output /dev/null \
  --retry 60 --retry-all-errors --retry-delay 1 "http://127.0.0.1:$bs_port/status"

# Seed identical realistic content into the oracle DB, then clone into OxShelf's separate DB
docker exec "$bs_name" php -r '
require "vendor/autoload.php";
$app = require "bootstrap/app.php";
$app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();
$admin = BookStack\Users\Models\User::find(1);
auth()->login($admin);
$shelf = app(BookStack\Entities\Repos\BookshelfRepo::class)->create(["name" => "Engineering", "description" => "Core docs"], []);
$book = app(BookStack\Entities\Repos\BookRepo::class)->create(["name" => "Platform Guide", "description" => "Architecture handbook"]);
$shelf->appendBook($book);
$chapter = app(BookStack\Entities\Repos\ChapterRepo::class)->create(["name" => "Core Services", "description" => "Runtime overview"], $book);
$pageRepo = app(BookStack\Entities\Repos\PageRepo::class);
$draft = $pageRepo->getNewDraftPage($chapter);
$page = $pageRepo->publishDraft($draft, ["name" => "System Overview", "html" => "<p>Overview content.</p>", "tags" => [["name" => "area", "value" => "platform"]]]);
BookStack\Activity\Models\View::incrementFor($shelf);
BookStack\Activity\Models\View::incrementFor($book);
BookStack\Activity\Models\View::incrementFor($page);
'

docker exec "$db_name" mariadb-dump -uroot -prootpw --single-transaction bookstack \
  | docker exec -i "$db_name" mariadb -uroot -prootpw oxshelf

mkdir -p "$tmp_dir/storage"
(
  cd "$tmp_dir"
  OXSHELF_LISTEN="127.0.0.1:$ox_port" \
  APP_URL="http://127.0.0.1:$ox_port" \
  APP_KEY="base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" \
  MCP_ENABLED=false \
  DB_HOST=127.0.0.1 DB_PORT="$db_port" DB_DATABASE=oxshelf \
  DB_USERNAME=ox DB_PASSWORD=oxpw \
  MAIL_DRIVER=array CACHE_DRIVER=array SESSION_DRIVER=file \
  "$ox_bin" migrate >/dev/null
)

(
  cd "$tmp_dir"
  OXSHELF_LISTEN="127.0.0.1:$ox_port" \
  APP_URL="http://127.0.0.1:$ox_port" \
  APP_KEY="base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" \
  MCP_ENABLED=false \
  DB_HOST=127.0.0.1 DB_PORT="$db_port" DB_DATABASE=oxshelf \
  DB_USERNAME=ox DB_PASSWORD=oxpw \
  MAIL_DRIVER=array CACHE_DRIVER=array SESSION_DRIVER=file \
  exec "$ox_bin" serve
) >"$tmp_dir/oxshelf.log" 2>&1 &
ox_pid=$!

curl --fail --silent --show-error --output /dev/null \
  --retry 30 --retry-all-errors --retry-delay 1 "http://127.0.0.1:$ox_port/status"

python3 -B conformance/bookstack/audit-parity.py \
  --static --repo "$root" \
  --live "http://127.0.0.1:$ox_port" \
  --oracle "http://127.0.0.1:$bs_port" \
  --email admin@admin.com --password password \
  --discover
