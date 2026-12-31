#!/bin/sh
# Builds oml-client-ffi, writes its Swift bindings into a temporary folder and checks that
# they compile, together with oml-client-ffi/examples/Use.swift. Needs a Swift compiler.
# Run it from rust/.
set -eu
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
cargo build --locked -p oml-client-ffi --features bindgen
target=$(cargo metadata --locked --format-version 1 --no-deps |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
case "$(uname -s)" in
    Darwin) library="$target/debug/liboml_client_ffi.dylib" ;;
    *) library="$target/debug/liboml_client_ffi.so" ;;
esac
"$target/debug/uniffi-bindgen" generate --library "$library" --language swift --out-dir "$out"
swiftc -typecheck -module-name OmlClientCheck \
    -Xcc -fmodule-map-file="$out/oml_client_ffiFFI.modulemap" -I "$out" \
    "$out/oml_client_ffi.swift" oml-client-ffi/examples/Use.swift
echo "the Swift bindings compile"
