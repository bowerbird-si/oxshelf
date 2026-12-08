#!/usr/bin/env bash
# Sequential end-to-end upgrade rehearsal: real PHP BookStack v26.09.3 -> OxShelf (ADR 0011 / T33).
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
fixture="$root/conformance/bookstack"
cd "$root"

db_engine="${1:-mariadb}"
case "$db_engine" in
  mariadb) db_image=mariadb:10.6 ;;
  mysql) db_image=mysql:8.0 ;;
  *) echo 'Usage: rehearse-upgrade.sh [mariadb|mysql]' >&2; exit 2 ;;
esac

oracle_image=oxshelf-bookstack-oracle:v26.09.3
if ! docker image inspect "$oracle_image" >/dev/null 2>&1; then
  echo "Cached $oracle_image not found; building..." >&2
  docker build --network "${OXSHELF_ORACLE_BUILD_NETWORK:-host}" --tag "$oracle_image" "$fixture" >&2
fi

if [[ -x "$HOME/.cache/oxshelf-target-guard.sh" ]]; then
  "$HOME/.cache/oxshelf-target-guard.sh" >&2
fi

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/oxshelf-target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_TEST_DEBUG=0
export CARGO_INCREMENTAL=0

cargo build --locked -p oxshelf --bin oxshelf >&2
oxshelf_bin="$CARGO_TARGET_DIR/debug/oxshelf"

run="oxshelf-rehearsal-$$"
label="io.bowerbird.oxshelf.rehearsal=$run"
db="$run-db"
oracle="$run-oracle"
work=$(mktemp -d "${TMPDIR:-/tmp}/oxshelf-rehearsal.XXXXXXXX")
serve_pid=""

cleanup() {
  local status=$? containers ids failed=0
  trap - EXIT
  trap '' HUP INT TERM
  if [[ -n "$serve_pid" ]]; then
    kill "$serve_pid" 2>/dev/null || true
    wait "$serve_pid" 2>/dev/null || true
  fi
  if containers=$(docker ps -aq --filter "label=$label"); then
    if [[ -n "$containers" ]]; then
      mapfile -t ids <<< "$containers"
      docker rm -fv "${ids[@]}" >/dev/null || failed=1
    fi
  else
    failed=1
  fi
  if containers=$(docker ps -aq --filter "label=$label") && [[ -z "$containers" ]]; then
    echo "Cleanup verified for $run (zero rehearsal containers remain)." >&2
  else
    echo "Could not verify container cleanup for $run: ${containers:-unknown}" >&2
    failed=1
  fi
  rm -rf -- "$work" || failed=1
  if (( failed && status == 0 )); then status=1; fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

read -r db_port app_port < <(python3 -c '
import socket
sockets = []
ports = []
for _ in range(2):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    ports.append(s.getsockname()[1])
    sockets.append(s)
for s in sockets:
    s.close()
print(ports[0], ports[1])
')

cat > "$work/init.sql" <<'SQL'
CREATE DATABASE bookstack CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'rehearsal'@'127.0.0.1' IDENTIFIED BY 'rehearsal-pass';
CREATE USER 'rehearsal'@'localhost' IDENTIFIED BY 'rehearsal-pass';
GRANT ALL ON bookstack.* TO 'rehearsal'@'127.0.0.1';
GRANT ALL ON bookstack.* TO 'rehearsal'@'localhost';
FLUSH PRIVILEGES;
SQL
chmod 0644 "$work/init.sql"

extra_db_args=()
if [[ "$db_engine" == mysql ]]; then
  # Confine the rehearsal listener strictly to loopback classic MySQL (no X Plugin port).
  extra_db_args=(--mysqlx=0)
fi

echo "Starting disposable $db_image on 127.0.0.1:$db_port (--network host)..." >&2
docker run --detach --name "$db" --label "$label" --network host \
  --env MYSQL_ROOT_PASSWORD=rehearsal-root \
  --tmpfs /var/lib/mysql:rw,size=512m \
  --mount "type=bind,source=$work/init.sql,target=/docker-entrypoint-initdb.d/init.sql,readonly" \
  "$db_image" \
  --bind-address=127.0.0.1 --port="$db_port" "${extra_db_args[@]}" \
  --character-set-server=utf8mb4 --collation-server=utf8mb4_unicode_ci >/dev/null

deadline=$((SECONDS + 180))
until docker exec --env MYSQL_PWD=rehearsal-pass "$db" \
    mysql --protocol=tcp -h 127.0.0.1 -P "$db_port" -u rehearsal bookstack -e 'SELECT 1' >/dev/null 2>&1; do
  if (( SECONDS >= deadline )) || [[ $(docker inspect --format '{{.State.Running}}' "$db") != true ]]; then
    docker logs "$db" >&2
    echo "Disposable rehearsal database failed to start." >&2
    exit 1
  fi
  sleep 1
done

# Stage an O_NOFOLLOW-clean application root sharing storage/ between PHP BookStack and OxShelf.
mkdir -p "$work/app/storage/uploads/images" \
  "$work/app/storage/uploads/files" \
  "$work/app/storage/framework/cache/data" \
  "$work/app/storage/framework/sessions" \
  "$work/app/storage/framework/views" \
  "$work/app/storage/logs" \
  "$work/php-cache"
cp -a "$root/lang" "$root/resources" "$root/public" "$root/LICENSE" "$root/NOTICE" "$work/app/"

app_key="base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY="
app_url="http://127.0.0.1:$app_port"

echo "Phase 1: Running PHP BookStack v26.09.3 migrations & seeder..." >&2
docker run --detach --name "$oracle" --label "$label" --network host \
  --user "$(id -u):$(id -g)" \
  --mount "type=bind,source=$work/app/storage,target=/bookstack/storage" \
  --mount "type=bind,source=$work/php-cache,target=/bookstack/bootstrap/cache" \
  --mount "type=bind,source=$fixture/seed-upgrade-rehearsal.php,target=/fixture/seed-upgrade-rehearsal.php,readonly" \
  --env APP_KEY="$app_key" \
  --env APP_URL="$app_url" \
  --env APP_TIMEZONE=Europe/Amsterdam \
  --env STORAGE_TYPE=local_secure_restricted \
  --env CACHE_DRIVER=array \
  --env SESSION_DRIVER=array \
  --env DB_CONNECTION=mysql \
  --env DB_HOST=127.0.0.1 \
  --env DB_PORT="$db_port" \
  --env DB_DATABASE=bookstack \
  --env DB_USERNAME=rehearsal \
  --env DB_PASSWORD=rehearsal-pass \
  --env DB_TABLE_PREFIX=bs_ \
  --entrypoint sleep "$oracle_image" infinity >/dev/null

docker exec "$oracle" php artisan migrate --force >&2
docker exec "$oracle" php /fixture/seed-upgrade-rehearsal.php > "$work/seed.json"
echo "Seeded BookStack v26.09.3 database:" >&2
cat "$work/seed.json" >&2

# Strictly sequential cutover: stop & remove PHP BookStack before OxShelf touches DB or storage/.
docker rm -fv "$oracle" >/dev/null

oxshelf_env=(
  env -i
  "PATH=$PATH"
  "HOME=$HOME"
  "APP_ENV=local"
  "APP_URL=$app_url"
  "APP_KEY=$app_key"
  "APP_TIMEZONE=Europe/Amsterdam"
  "STORAGE_TYPE=local_secure_restricted"
  "MCP_ENABLED=true"
  "DB_CONNECTION=mysql"
  "DB_HOST=127.0.0.1"
  "DB_PORT=$db_port"
  "DB_DATABASE=bookstack"
  "DB_USERNAME=rehearsal"
  "DB_PASSWORD=rehearsal-pass"
  "DB_TABLE_PREFIX=bs_"
  "BCRYPT_ROUNDS=4"
  "MAIL_DRIVER=array"
  "CACHE_DRIVER=file"
  "SESSION_DRIVER=file"
  "OXSHELF_LISTEN=127.0.0.1:$app_port"
)

echo "Phase 2: OxShelf dry-run upgrade audit..." >&2
(cd "$work/app" && "${oxshelf_env[@]}" "$oxshelf_bin" oxshelf:migrate-from-bookstack --dry-run --json) > "$work/dry-run.json"

db_query() {
  docker exec --env MYSQL_PWD=rehearsal-pass "$db" \
    mysql --protocol=tcp -h 127.0.0.1 -P "$db_port" -u rehearsal -N -B bookstack -e "$1"
}

dry_tables=$(db_query "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='bookstack' AND table_type='BASE TABLE'")
dry_migrations=$(db_query "SELECT COUNT(*) FROM bs_migrations")
dry_ox_ledger=$(db_query "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='bookstack' AND table_name='bs_oxshelf_migrations'")

python3 - "$work/dry-run.json" "$dry_tables" "$dry_migrations" "$dry_ox_ledger" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
tables, migrations, ox_ledger = map(int, sys.argv[2:5])
assert report["mode"] == "dry-run", report
assert report["table_prefix"] == "bs_", report
assert report["baseline"]["compatible"] is True, report
assert report["baseline"]["table_count"] == 41, report
assert report["baseline"]["migration_count"] == 103, report
assert report["baseline"]["external_auth_id_utf8mb4_bin"] is True, report
assert report["mfa_values"]["legacy_rows"] >= 2, report
assert report["mfa_values"]["v1_rows"] == 0, report
assert report["mfa_values"]["unreadable_rows"] == 0, report
assert report["mfa_values"]["all_legacy_decryptable"] is True, report
assert report["oxshelf_migrations"]["ledger_present"] is False, report
seed_roles = [r["name"] for r in report["oxshelf_migrations"]["access_mcp_seed_roles"]]
assert "Admin" in seed_roles and "Rehearsal Editor" in seed_roles, seed_roles
assert report["storage"]["images"] == "local_secure_restricted", report
assert report["storage"]["restricted_directory_ready"] is True, report
assert report["storage"]["restricted_image_rows"] == 3, report
assert tables == 41, f"dry-run altered table count: {tables}"
assert migrations == 103, f"dry-run altered bs_migrations count: {migrations}"
assert ox_ledger == 0, f"dry-run created bs_oxshelf_migrations: {ox_ledger}"
print("Dry-run assertions passed (zero DB writes).")
PY

echo "Phase 3: OxShelf one-way apply + index rebuild..." >&2
(cd "$work/app" && "${oxshelf_env[@]}" "$oxshelf_bin" oxshelf:migrate-from-bookstack --apply --rebuild-indexes --json) > "$work/apply.json"

apply_migrations=$(db_query "SELECT COUNT(*) FROM bs_migrations")
mcp_roles=$(db_query "SELECT r.display_name FROM bs_roles r JOIN bs_permission_role pr ON pr.role_id=r.id JOIN bs_role_permissions rp ON rp.id=pr.permission_id WHERE rp.name='access-mcp' ORDER BY r.id")

python3 - "$work/apply.json" "$apply_migrations" "$mcp_roles" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
migrations = int(sys.argv[2])
mcp_roles = [line.strip() for line in sys.argv[3].splitlines() if line.strip()]
assert report["mode"] == "apply", report
assert report["baseline"]["table_count"] == 41, report
assert report["baseline"]["migration_count"] == 103, report
assert report["oxshelf_migrations"]["ledger_present"] is True, report
assert report["oxshelf_migrations"]["pending"] == [], report
assert migrations == 103, f"bs_migrations changed: {migrations}"
assert "Admin" in mcp_roles and "Rehearsal Editor" in mcp_roles, mcp_roles
assert "Viewer" not in mcp_roles and "Public" not in mcp_roles, mcp_roles
print("Apply assertions passed; access-mcp seeded to:", mcp_roles)
PY

echo "Phase 4: Booting live oxshelf serve on 127.0.0.1:$app_port..." >&2
(cd "$work/app" && exec "${oxshelf_env[@]}" "$oxshelf_bin" serve) > "$work/oxshelf.log" 2>&1 &
serve_pid=$!

deadline=$((SECONDS + 60))
until curl -sf "http://127.0.0.1:$app_port/status" >/dev/null 2>&1; do
  if (( SECONDS >= deadline )) || ! kill -0 "$serve_pid" 2>/dev/null; then
    cat "$work/oxshelf.log" >&2 || true
    echo "oxshelf serve failed to become ready." >&2
    exit 1
  fi
  sleep 0.25
done

echo "Phase 5: Running live HTTP verification against OxShelf..." >&2
python3 - "$app_url" "$work/seed.json" <<'PY'
import base64, hashlib, hmac, http.cookiejar, json, re, struct, sys, time, urllib.error, urllib.parse, urllib.request

base_url = sys.argv[1].rstrip("/")
seed = json.load(open(sys.argv[2]))

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

def make_client():
    jar = http.cookiejar.CookieJar()
    opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar), NoRedirect())
    return opener, jar

def request(opener, method, path, data=None, headers=None):
    url = base_url + path
    hdrs = dict(headers or {})
    body = None
    if data is not None:
        if isinstance(data, dict):
            body = urllib.parse.urlencode(data).encode("utf-8")
            hdrs.setdefault("Content-Type", "application/x-www-form-urlencoded")
        else:
            body = data
    req = urllib.request.Request(url, data=body, headers=hdrs, method=method)
    try:
        with opener.open(req, timeout=15) as resp:
            return resp.status, dict(resp.headers.items()), resp.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers.items()), e.read()

def extract_csrf(html_bytes):
    text = html_bytes.decode("utf-8", errors="replace")
    m = re.search(r'name="_token"\s+value="([^"]+)"', text)
    assert m, f"Missing CSRF token in HTML snippet: {text[:400]}"
    return m.group(1)

def compute_totp(secret_b32, for_time=None):
    if for_time is None:
        for_time = int(time.time())
    step = for_time // 30
    key = base64.b32decode(secret_b32.upper())
    msg = struct.pack(">Q", step)
    digest = hmac.new(key, msg, hashlib.sha1).digest()
    offset = digest[-1] & 0x0F
    code = (struct.unpack(">I", digest[offset:offset + 4])[0] & 0x7FFFFFFF) % 1_000_000
    return f"{code:06d}"

def header_ci(headers, name):
    target = name.lower()
    for k, v in headers.items():
        if k.lower() == target:
            return v
    return ""

# 1. GET /status
guest, _ = make_client()
st, hdrs, body = request(guest, "GET", "/status")
assert st == 200, (st, body)
assert json.loads(body) == {"database": True, "cache": True, "session": True}, body

# 2. Admin login with legacy $2y$ password + real-time TOTP verification
admin, _ = make_client()
st, _, html = request(admin, "GET", "/login")
assert st == 200
csrf = extract_csrf(html)
st, hdrs, body = request(admin, "POST", "/login", {
    "_token": csrf,
    "email": "admin@rehearsal.test",
    "password": "rehearsal-admin-pass",
})
assert st == 302 and header_ci(hdrs, "location").endswith("/mfa/verify"), (st, hdrs, body[:200])

st, _, html = request(admin, "GET", "/mfa/verify")
assert st == 200
csrf = extract_csrf(html)
totp_code = compute_totp(seed["totp_secret"])
st, hdrs, body = request(admin, "POST", "/mfa/totp/verify", {
    "_token": csrf,
    "code": totp_code,
})
assert st == 302 and header_ci(hdrs, "location") in ("/", base_url + "/"), (st, hdrs, body[:200])

# Confirm admin authenticated session can access admin-only page and private book
st, _, body = request(admin, "GET", "/settings/users")
assert st == 200 and b"Rehearsal Admin" in body, st

# 3. Member login with legacy $2y$ password + legacy backup code verification
member, _ = make_client()
st, _, html = request(member, "GET", "/login")
assert st == 200
st, hdrs, body = request(member, "POST", "/login", {
    "_token": extract_csrf(html),
    "email": "member@rehearsal.test",
    "password": "rehearsal-member-pass",
})
assert st == 302 and header_ci(hdrs, "location").endswith("/mfa/verify"), (st, hdrs)

st, _, html = request(member, "GET", "/mfa/verify?method=backup_codes")
assert st == 200
st, hdrs, body = request(member, "POST", "/mfa/backup_codes/verify", {
    "_token": extract_csrf(html),
    "code": seed["backup_code_to_spend"],
})
assert st == 302 and header_ci(hdrs, "location") in ("/", base_url + "/"), (st, hdrs)

# Verify spent backup code cannot be replayed in a new login session
member_replay, _ = make_client()
st, _, html = request(member_replay, "GET", "/login")
assert st == 200
st, hdrs, _ = request(member_replay, "POST", "/login", {
    "_token": extract_csrf(html),
    "email": "member@rehearsal.test",
    "password": "rehearsal-member-pass",
})
assert st == 302 and header_ci(hdrs, "location").endswith("/mfa/verify")
st, _, html = request(member_replay, "GET", "/mfa/verify?method=backup_codes")
st, hdrs, _ = request(member_replay, "POST", "/mfa/backup_codes/verify", {
    "_token": extract_csrf(html),
    "code": seed["backup_code_to_spend"],
})
assert st == 302 and "/mfa/verify" in header_ci(hdrs, "location"), (st, hdrs)

# 4. Restricted viewer login with legacy $2y$ password (no MFA)
viewer, _ = make_client()
st, _, html = request(viewer, "GET", "/login")
assert st == 200
st, hdrs, _ = request(viewer, "POST", "/login", {
    "_token": extract_csrf(html),
    "email": "viewer@rehearsal.test",
    "password": "rehearsal-viewer-pass",
})
assert st == 302 and header_ci(hdrs, "location") in ("/", base_url + "/"), (st, hdrs)

# 5. local_secure_restricted image & thumbnail authorization
for path in [seed["private_image_path"], seed["private_thumb_path"], seed["private_cover_path"]]:
    st, hdrs, body = request(admin, "GET", path)
    assert st == 200 and header_ci(hdrs, "content-type") == "image/png" and body.startswith(b"\x89PNG"), (path, st, hdrs)
    st, _, _ = request(viewer, "GET", path)
    assert st == 404, (path, "viewer", st)
    st, _, _ = request(guest, "GET", path)
    assert st == 404, (path, "guest", st)

for path in [seed["public_image_path"], seed["public_thumb_path"]]:
    for name, cli in [("admin", admin), ("viewer", viewer), ("guest", guest)]:
        st, hdrs, body = request(cli, "GET", path)
        assert st == 200 and header_ci(hdrs, "content-type") == "image/png" and body.startswith(b"\x89PNG"), (path, name, st)

# 6. Overlapping entity IDs (shelf 1, book 1, chapter 1, page 1) + private book/page 2
for path, expected in [
    ("/shelves/shared-shelf", b"Rehearsal Shelf 1"),
    ("/books/shared-book", b"Rehearsal Book 1"),
    ("/books/shared-book/chapter/shared-chapter", b"Rehearsal Chapter 1"),
    ("/books/shared-book/page/shared-page", b"Rehearsal Page One"),
    ("/books/shared-book/page/shared-page", b"Rehearsal comment on page 1"),
    ("/books/shared-book/chapter/shared-chapter/references", b"Rehearsal Page 1"),
]:
    st, _, body = request(viewer, "GET", path)
    assert st == 200 and expected in body, (path, st, expected)

st, _, body = request(viewer, "GET", f"/attachments/{seed['attachment_id']}")
assert st == 200 and b"OxShelf rehearsal attachment payload" in body, (st, body[:200])

for path in ["/books/private-vault", "/books/private-vault/page/secret-blueprint"]:
    st, _, _ = request(admin, "GET", path)
    assert st == 200, (path, "admin", st)
    st, _, _ = request(viewer, "GET", path)
    assert st == 404, (path, "viewer", st)
    st, _, _ = request(guest, "GET", path)
    assert st == 404, (path, "guest", st)

# 7. Search honors permissions
st, _, body = request(viewer, "GET", "/search?term=RehearsalBeaconAlpha")
assert st == 200 and b"Rehearsal Page 1" in body, st
st, _, body = request(viewer, "GET", "/search?term=VaultSecretOmega")
assert st == 200 and b"Secret Blueprint 2" not in body, st
st, _, body = request(admin, "GET", "/search?term=VaultSecretOmega")
assert st == 200 and b"Secret Blueprint 2" in body, st

# 8. REST API with legacy API tokens respecting Europe/Amsterdam expiry
api_cli, _ = make_client()
st, _, body = request(api_cli, "GET", "/api/books", headers={
    "Authorization": f"Token {seed['active_api_token']}",
})
assert st == 200, (st, body)
books_json = json.loads(body)
slugs = [b["slug"] for b in books_json["data"]]
assert "shared-book" in slugs and "private-vault" not in slugs, slugs

st, _, body = request(api_cli, "GET", "/api/books", headers={
    "Authorization": f"Token {seed['expired_api_token']}",
})
assert st == 403, (st, body)
err_json = json.loads(body)
assert "expired" in err_json["error"]["message"].lower(), err_json

# 9. MCP OAuth discovery
st, _, body = request(guest, "GET", "/.well-known/oauth-protected-resource/mcp")
assert st == 200, (st, body)
prm = json.loads(body)
assert prm["resource"] == f"{base_url}/mcp", prm
assert base_url in prm["authorization_servers"], prm

st, _, body = request(guest, "GET", "/.well-known/oauth-authorization-server")
assert st == 200, (st, body)
asm = json.loads(body)
assert asm["issuer"] == base_url, asm

print("All live HTTP verification checks passed.")
PY

# Verify one-way rewrite in DB directly before stopping server.
admin_mfa=$(db_query "SELECT value FROM bs_mfa_values WHERE user_id=1 AND method='totp'")
member_id=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["member_id"])' "$work/seed.json")
editor_role_id=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["editor_role_id"])' "$work/seed.json")
member_mfa=$(db_query "SELECT value FROM bs_mfa_values WHERE user_id=$member_id AND method='backup_codes'")

[[ "$admin_mfa" == oxshelf-mfa:v1:* ]] || { echo "Admin TOTP row was not rewritten to v1!" >&2; exit 1; }
[[ "$member_mfa" == oxshelf-mfa:v1:* ]] || { echo "Member backup_codes row was not rewritten to v1!" >&2; exit 1; }

kill "$serve_pid" 2>/dev/null || true
wait "$serve_pid" 2>/dev/null || true
serve_pid=""

echo "Phase 6: Revoking access-mcp from Editor role and re-running --apply..." >&2
db_query "DELETE pr FROM bs_permission_role pr JOIN bs_role_permissions rp ON rp.id=pr.permission_id WHERE pr.role_id=$editor_role_id AND rp.name='access-mcp'"

(cd "$work/app" && "${oxshelf_env[@]}" "$oxshelf_bin" oxshelf:migrate-from-bookstack --apply --json) > "$work/reapply.json"

editor_has_mcp=$(db_query "SELECT COUNT(*) FROM bs_permission_role pr JOIN bs_role_permissions rp ON rp.id=pr.permission_id WHERE pr.role_id=$editor_role_id AND rp.name='access-mcp'")
admin_has_mcp=$(db_query "SELECT COUNT(*) FROM bs_permission_role pr JOIN bs_role_permissions rp ON rp.id=pr.permission_id JOIN bs_roles r ON r.id=pr.role_id WHERE r.system_name='admin' AND rp.name='access-mcp'")
final_migrations=$(db_query "SELECT COUNT(*) FROM bs_migrations")

python3 - "$work/reapply.json" "$editor_has_mcp" "$admin_has_mcp" "$final_migrations" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
editor_mcp, admin_mcp, migrations = map(int, sys.argv[2:5])
assert editor_mcp == 0, f"access-mcp was re-seeded onto revoked editor role: {editor_mcp}"
assert admin_mcp == 1, f"admin lost access-mcp: {admin_mcp}"
assert migrations == 103, f"bs_migrations altered: {migrations}"
assert report["mfa_values"]["v1_rows"] == 2, report
assert report["mfa_values"]["legacy_rows"] == 0, report
assert report["mfa_values"]["unreadable_rows"] == 0, report
assert report["mfa_values"]["all_legacy_decryptable"] is True, report
assert report["oxshelf_migrations"]["pending"] == [], report
print("Post-revocation idempotence & MFA v1 report assertions passed.")
PY

echo "Sequential PHP BookStack v26.09.3 -> OxShelf upgrade rehearsal PASSED ($db_image)."
