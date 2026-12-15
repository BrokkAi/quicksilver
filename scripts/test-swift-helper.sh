#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/qs-swift-native.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
host=$(swiftc -print-target-info | python3 -c 'import json,sys; print(json.load(sys.stdin)["paths"]["runtimeResourcePath"] + "/host")')
swiftc -parse-as-library -module-cache-path "$tmp/module-cache" -I "$host" -L "$host" \
  -Xlinker -rpath -Xlinker "$host" "$root/src/lang/swift/helper.swift" -o "$tmp/helper"
swiftc -parse-as-library -module-cache-path "$tmp/module-cache" -I "$host" -L "$host" \
  -Xlinker -rpath -Xlinker "$host" -D QS_SWIFT_TEST \
  "$root/src/lang/swift/helper.swift" "$root/tests/swift_native/main.swift" -o "$tmp/tests"
"$tmp/tests" "$tmp" "$tmp/helper"
