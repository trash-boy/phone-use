#!/bin/sh
# Build only the on-device adapter. The host never needs a JVM at runtime.
set -eu
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
: "${sdk:?Set ANDROID_HOME to the Android SDK directory}"
jar="$sdk/platforms/android-35/android.jar"
d8="$sdk/build-tools/35.0.0/d8"
out=${1:-target/android-ui}
mkdir -p "$out"
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
javac -source 8 -target 8 -bootclasspath "$jar" -d "$work" "$(dirname "$0")/WindowReader.java"
"$d8" --lib "$jar" --min-api 34 --output "$work" "$work"/phoneuse/*.class
mv "$work/classes.dex" "$out/phone-use-windows.dex"
