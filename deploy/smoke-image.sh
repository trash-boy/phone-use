#!/usr/bin/env bash
# Check packaged assets and run a credential-free HTTP/authentication smoke test.
set -euo pipefail
image=${1:?Usage: smoke-image.sh IMAGE}
container=
scratch=$(mktemp -d)
config_response=$scratch/config
ipa=$scratch/WDA.ipa
cleanup() {
  result=$?
  if [[ -n $container ]]; then
    if (( result != 0 )); then docker logs --tail 80 "$container" || true; fi
    docker rm -f "$container" >/dev/null 2>&1 || true
  fi
  rm -f "$config_response" "$ipa"
  rmdir "$scratch"
  exit "$result"
}
trap cleanup EXIT
smoke_token=ci-image-smoke-only
container=$(docker run --detach \
  -p 127.0.0.1:18787:8787 \
  -e HOST=0.0.0.0 -e PORT=8787 \
  -e "CONTROL_ACCESS_TOKEN=${smoke_token}" \
  -e ALLOWED_ORIGINS=https://phone.invalid -e PUBLIC_BASE_URL=https://phone.invalid \
  "$image")
# The runtime image has no Python dependency. Check the IPA without extracting it.
docker cp "$container:/usr/share/phone-use/WDA-unsigned.ipa" "$ipa"
unzip -tqq "$ipa"
runner=Payload/WebDriverAgentRunner-Runner.app
for entry in Info.plist WebDriverAgentRunner-Runner; do
  size=$(unzip -p "$ipa" "$runner/$entry" | wc -c)
  test "$size" -gt 0
done
docker exec -i "$container" sh -eu <<'CHECK'
for notice in \
  /usr/share/licenses/WebDriverAgent/LICENSE \
  /usr/share/licenses/plume_core/LICENSE \
  /usr/share/licenses/plume_store/LICENSE \
  /usr/share/licenses/omnisette/LICENSE \
  /usr/share/licenses/apple-codesign/LICENSE \
  /usr/share/licenses/idevice/LICENSE.txt \
  /usr/share/licenses/jktcp/LICENSE \
  /usr/share/doc/phone-use/LICENSE \
  /usr/share/doc/phone-use/THIRD_PARTY.md \
  /usr/share/doc/phone-use/GATEWAY_LICENSES.html \
  /app/THIRD_PARTY.md \
  /app/dist/licenses/rust-wasm.html \
  /app/dist/licenses/scrcpy-LICENSE.txt \
  /app/dist/licenses/scrcpy-NOTICE.txt \
  /app/dist/licenses/tango-MIT.txt \
  /usr/share/doc/phone-use/OCR_LICENSES.html \
  /usr/share/phone-use/ocr/LICENSE; do
  test -s "$notice" || { echo "Missing $notice" >&2; exit 1; }
done
test ! -e /usr/share/doc/phone-use/THIRD_PARTY_LICENSES.html
phone-use-ocr --prepare
CHECK
# Use only the synthetic test raster. Exercise the actual CPU model in Linux.
fixture=$(dirname "$0")/../apps/gateway/tests/fixtures/ocr-bilingual.png
encoded=$(base64 < "$fixture" | tr -d '\r\n')
printf '{"id":"smoke","imageBase64":"%s"}\n' "$encoded" | \
  docker exec -i "$container" phone-use-ocr | \
  jq -e '.id == "smoke" and .width == 384 and .height == 160 and
    ([.lines[].text] | join("") | gsub(" "; "") == "设置中心Phone123")' >/dev/null
# Docker may accept the connection before the gateway starts listening, then reset it.
# Keep retry output in a file so a partial response cannot corrupt the JSON check.
curl --fail --silent --show-error --retry 30 --retry-delay 2 --retry-connrefused \
  --retry-all-errors --max-time 5 --retry-max-time 90 --output "$config_response" \
  http://127.0.0.1:18787/api/config
jq -e --arg revision "${EXPECTED_BUILD_REVISION:-}" '
  type == "object" and ($revision == "" or (.build != "dev" and .build == $revision))
' "$config_response" >/dev/null
curl --fail --silent --show-error http://127.0.0.1:18787/ > /dev/null
status=$(curl --silent --show-error -o /dev/null -w '%{http_code}' \
  -X POST http://127.0.0.1:18787/api/sessions)
test "$status" = 401
mcp_status=$(curl --silent --show-error -o /dev/null -w '%{http_code}' \
  -X POST http://127.0.0.1:18787/mcp)
test "$mcp_status" = 401
status=$(curl --silent --show-error --max-time 5 -o "$config_response" -w '%{http_code}' \
  -H "Authorization: Bearer $smoke_token" http://127.0.0.1:18787/api/sessions)
test "$status" = 200
jq -e '. == {"sessions": []}' "$config_response" >/dev/null
