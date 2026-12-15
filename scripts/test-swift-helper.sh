#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/qs-swift-native.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
host=$(swiftc -print-target-info | python3 -c 'import json,sys; print(json.load(sys.stdin)["paths"]["runtimeResourcePath"] + "/host")')
src="$root/src/lang/swift"
compile_helper() {
  swiftc -parse-as-library -module-cache-path "$tmp/module-cache" -I "$host" -L "$host" \
    -Xlinker -rpath -Xlinker "$host" -import-objc-header "$src/index.h" \
    "$src/helper.swift" "$src/index.swift" "$@"
}
compile_helper -o "$tmp/helper"
compile_helper -D QS_SWIFT_TEST "$root/tests/swift_native/main.swift" -o "$tmp/tests"
"$tmp/tests" "$tmp" "$tmp/helper"
