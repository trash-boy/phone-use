#!/bin/sh
# Package the official unsigned device runner for both Docker images.
set -eu

# Keep these pins in sync with crates/ictl-daemon/src/wda_pkg.rs.
WDA_VERSION=v16.15.3
WDA_SHA256=2176793538d902f6b1e61291e9997f68d306541f222ea715d256a7c6ce9d4fc5

out=${1:?usage: package-wda.sh OUTPUT_DIRECTORY}
mkdir -p "$out/licenses/WebDriverAgent"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

curl -fsSL --retry 3 -o wda.zip \
    "https://github.com/appium/WebDriverAgent/releases/download/${WDA_VERSION}/WebDriverAgentRunner-Runner.zip"
printf '%s  wda.zip\n' "$WDA_SHA256" | sha256sum -c -
mkdir Payload
unzip -q wda.zip -d Payload
test -s Payload/WebDriverAgentRunner-Runner.app/Info.plist
zip -qry WDA-unsigned.ipa Payload

curl -fsSL --retry 3 -o LICENSE \
    "https://raw.githubusercontent.com/appium/WebDriverAgent/${WDA_VERSION}/LICENSE"
test -s LICENSE
install -m 644 LICENSE "$out/licenses/WebDriverAgent/LICENSE"
install -m 644 WDA-unsigned.ipa "$out/WDA-unsigned.ipa"
