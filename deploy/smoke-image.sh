#!/usr/bin/env bash
# Check packaged assets and run a credential-free HTTP/authentication smoke test.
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
docker exec -i "$container" python3 - <<'PYTHON'
from pathlib import Path
from zipfile import ZipFile

with ZipFile("/usr/share/iphone-control/WDA-unsigned.ipa") as ipa:
    runner = "Payload/WebDriverAgentRunner-Runner.app/"
    assert ipa.getinfo(runner + "Info.plist").file_size > 0
    assert ipa.getinfo(runner + "WebDriverAgentRunner-Runner").file_size > 0
    assert ipa.testzip() is None

for notice in (
    "/usr/share/licenses/WebDriverAgent/LICENSE",
    "/usr/share/licenses/plume_core/LICENSE",
    "/usr/share/licenses/plume_store/LICENSE",
    "/usr/share/licenses/omnisette/LICENSE",
    "/usr/share/licenses/apple-codesign/LICENSE",
    "/usr/share/licenses/idevice/LICENSE.txt",
    "/usr/share/licenses/jktcp/LICENSE",
    "/usr/share/doc/iphone-control/LICENSE",
    "/usr/share/doc/iphone-control/THIRD_PARTY.md",
    "/usr/share/doc/iphone-control/GATEWAY_LICENSES.html",
    "/app/THIRD_PARTY.md",
    "/app/dist/licenses/rust-wasm.html",
    "/app/dist/licenses/scrcpy-LICENSE.txt",
    "/app/dist/licenses/scrcpy-NOTICE.txt",
    "/app/dist/licenses/tango-MIT.txt",
):
    assert Path(notice).stat().st_size > 0, notice

assert not Path("/usr/share/doc/iphone-control/THIRD_PARTY_LICENSES.html").exists()
PYTHON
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
