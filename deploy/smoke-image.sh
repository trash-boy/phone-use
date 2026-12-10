#!/usr/bin/env bash
# Run a credential-free HTTP/authentication check against the final release image.
set -euo pipefail
image=${1:?Usage: smoke-image.sh IMAGE}
container=phone-use-ci-smoke
config_response=$(mktemp)
cleanup() {
  result=$?
  if (( result != 0 )); then docker logs --tail 80 "$container" || true; fi
  docker rm -f "$container" >/dev/null 2>&1 || true
  rm -f "$config_response"
  exit "$result"
}
trap cleanup EXIT
smoke_token=ci-image-smoke-only
docker run --detach --name "$container" \
  -p 127.0.0.1:18787:8787 \
  -e HOST=0.0.0.0 -e PORT=8787 \
  -e "CONTROL_ACCESS_TOKEN=${smoke_token}" \
  -e ALLOWED_ORIGINS=https://phone.invalid -e PUBLIC_BASE_URL=https://phone.invalid \
  "$image"
# Docker may accept the connection before the gateway starts listening, then reset it.
# Keep retry output in a file so a partial response cannot corrupt the JSON check.
curl --fail --silent --show-error --retry 30 --retry-delay 2 --retry-connrefused \
  --retry-all-errors --max-time 5 --retry-max-time 90 --output "$config_response" \
  http://127.0.0.1:18787/api/config
python3 - "$config_response" "${EXPECTED_BUILD_REVISION:-}" <<'PYTHON'
import json, sys
with open(sys.argv[1]) as f:
    config = json.load(f)
assert isinstance(config, dict)
if sys.argv[2]:
    assert config.get("build") != "dev", config
    assert config.get("build") == sys.argv[2], config
PYTHON
curl --fail --silent --show-error http://127.0.0.1:18787/ > /dev/null
status=$(curl --silent --show-error -o /dev/null -w '%{http_code}' \
  -X POST http://127.0.0.1:18787/api/sessions)
test "$status" = 401
mcp_status=$(curl --silent --show-error -o /dev/null -w '%{http_code}' \
  -X POST http://127.0.0.1:18787/mcp)
test "$mcp_status" = 401
python3 - "$smoke_token" <<'PY'
import json, sys, urllib.request
req = urllib.request.Request(
    "http://127.0.0.1:18787/api/sessions",
    headers={"Authorization": "Bearer " + sys.argv[1]},
)
with urllib.request.urlopen(req, timeout=5) as r:
    assert r.status == 200 and json.loads(r.read().decode()) == {"sessions": []}
PY
