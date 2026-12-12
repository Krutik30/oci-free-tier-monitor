#!/usr/bin/env bash
# End-to-end smoke test: start a real InfraPulse binary on a temporary port,
# sign in, and check that every API endpoint returns real host data.
# Used by CI; also handy on any Linux machine:  scripts/smoke-test.sh target/debug/infrapulse
set -euo pipefail

BIN="${1:-target/debug/infrapulse}"
PORT="${SMOKE_PORT:-18080}"
BASE="http://127.0.0.1:$PORT"
DIR="$(mktemp -d)"
PID=""
cleanup() {
  if [ -n "$PID" ]; then kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; fi
  rm -rf "$DIR"
}
trap cleanup EXIT
fail() { echo "SMOKE TEST FAILED: $*" >&2; [ -f "$DIR/server.log" ] && tail -n 40 "$DIR/server.log" >&2; exit 1; }

command -v jq >/dev/null || fail "jq is required"
[ -x "$BIN" ] || fail "binary not found: $BIN"

cat > "$DIR/test.env" <<EOF
INFRAPULSE_BIND=127.0.0.1:$PORT
INFRAPULSE_DATA_DIR=$DIR/data
INFRAPULSE_COLLECT_INTERVAL_SECS=5
INFRAPULSE_OCI_METADATA=off
EOF

echo "== init"
PASSWORD="$("$BIN" init --config "$DIR/test.env")"
[ -n "$PASSWORD" ] || fail "init did not print a password"
[ -z "$("$BIN" init --config "$DIR/test.env" 2>/dev/null)" ] || fail "second init must not create a new password"
[ "$(stat -c %a "$DIR/data/infrapulse.db")" = "600" ] || fail "database file is not mode 600"

echo "== serve"
"$BIN" serve --config "$DIR/test.env" > "$DIR/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 30); do
  curl -fsS "$BASE/api/health" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "$BASE/api/health" | jq -e '.status == "ok"' >/dev/null || fail "health endpoint"

echo "== static assets"
curl -fsS "$BASE/" | grep -q '<title>InfraPulse</title>' || fail "index.html"
curl -fsS "$BASE/app.js" | grep -q 'InfraPulse dashboard' || fail "app.js"
curl -fsSI "$BASE/" | grep -qi '^content-security-policy:' || fail "CSP header missing"

echo "== auth required"
code="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/overview")"
[ "$code" = 401 ] || fail "unauthenticated /api/overview returned $code"
code="$(curl -s -o /dev/null -w '%{http_code}' -H 'content-type: application/json' \
  -d '{"username":"admin","password":"wrong-password"}' "$BASE/api/auth/login")"
[ "$code" = 401 ] || fail "wrong password returned $code"

echo "== login"
jq -n --arg p "$PASSWORD" '{username: "admin", password: $p}' > "$DIR/login.json"
curl -fsS -c "$DIR/jar" -H 'content-type: application/json' --data @"$DIR/login.json" "$BASE/api/auth/login" >/dev/null \
  || fail "login"
get() { curl -fsS -b "$DIR/jar" "$BASE$1"; }

echo "== waiting for collectors"
for _ in $(seq 1 40); do
  if get /api/services >/dev/null 2>&1 && get /api/metrics/current >/dev/null 2>&1; then break; fi
  sleep 1
done
sleep 6  # at least one more cycle so CPU and network deltas exist

echo "== endpoints"
get /api/overview         | jq -e '.host.hostname != "" and .metrics.cpu.logical_cores > 0 and .metrics.memory.total > 0' >/dev/null || fail "overview"
get /api/host             | jq -e '.host.cpu.logical_cores > 0 and (.filesystems | length) > 0' >/dev/null || fail "host"
get /api/oci              | jq -e '.status == "disabled"' >/dev/null || fail "oci"
get /api/metrics/current  | jq -e '.memory.used_pct >= 0 and .cpu.usage_pct >= 0' >/dev/null || fail "metrics/current"
get "/api/metrics/history?range=1h" | jq -e '(.points | length) >= 1' >/dev/null || fail "metrics/history"
get "/api/processes?sort=mem&limit=5" | jq -e '.total > 0 and (.processes | length) <= 5' >/dev/null || fail "processes"
get /api/services         | jq -e '(.known | length) == 5' >/dev/null || fail "services"
get /api/advisor          | jq -e '(.recommendations | length) == 7 and (.capacity.total.mem_bytes > 0)' >/dev/null || fail "advisor"
get /api/alerts           | jq -e 'type == "array"' >/dev/null || fail "alerts"
get /api/settings         | jq -e '.settings.collect_interval_secs == 5 and .runtime.loopback_only == true' >/dev/null || fail "settings"

echo "== settings update needs CSRF header"
get /api/settings | jq '.settings | .retention_days = 3' > "$DIR/settings.json"
code="$(curl -s -o /dev/null -w '%{http_code}' -b "$DIR/jar" -X PUT -H 'content-type: application/json' --data @"$DIR/settings.json" "$BASE/api/settings")"
[ "$code" = 403 ] || fail "PUT without CSRF header returned $code"
curl -fsS -b "$DIR/jar" -X PUT -H 'content-type: application/json' -H 'x-infrapulse-csrf: 1' \
  --data @"$DIR/settings.json" "$BASE/api/settings" | jq -e '.retention_days == 3' >/dev/null || fail "settings update"

echo "== API token is read-only"
TOKEN="$(curl -fsS -b "$DIR/jar" -X POST -H 'content-type: application/json' -H 'x-infrapulse-csrf: 1' \
  -d '{"name":"smoke"}' "$BASE/api/tokens" | jq -r .token)"
curl -fsS -H "Authorization: Bearer $TOKEN" "$BASE/api/metrics/current" >/dev/null || fail "token GET"
code="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $TOKEN" -X PUT \
  -H 'content-type: application/json' --data @"$DIR/settings.json" "$BASE/api/settings")"
[ "$code" = 403 ] || fail "token PUT returned $code"

echo "== password is not in the logs"
if grep -qF "$PASSWORD" "$DIR/server.log"; then fail "admin password appeared in the server log"; fi

echo "SMOKE TEST PASSED"
