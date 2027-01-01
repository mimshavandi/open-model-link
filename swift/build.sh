#!/bin/sh
# Builds what Package.swift needs and the repository does not keep:
#   build/OmlClientFFI.xcframework          oml-client-ffi as a static library for iOS
#                                           devices, the iOS Simulator and macOS
#   Sources/OpenModelLink/Generated/*.swift the interface, written by UniFFI
# Needs a Mac with Apple silicon, Xcode, and the Rust targets named below
# (rustup target add aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin).
# Intel Macs and Intel simulators are not built.
set -eu
cd "$(dirname "$0")"
here=$(pwd)
rust="$here/../rust"
# The oldest systems Package.swift names.
export IPHONEOS_DEPLOYMENT_TARGET=15.0
export MACOSX_DEPLOYMENT_TARGET=12.0

target=$(cd "$rust" && cargo metadata --locked --format-version 1 --no-deps |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')

# The tool that writes the Swift file, and a library to read the interface from.
(cd "$rust" && cargo build --locked -p oml-client-ffi --features bindgen)
generated="$here/Sources/OpenModelLink/Generated"
headers="$here/build/headers/oml_client_ffiFFI"
rm -rf "$here/build" "$generated"
mkdir -p "$generated" "$headers"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$target/debug/uniffi-bindgen" generate --library "$target/debug/liboml_client_ffi.dylib" \
    --language swift --out-dir "$tmp"
cp "$tmp/oml_client_ffi.swift" "$generated/"
cp "$tmp/oml_client_ffiFFI.h" "$headers/"
# In a folder of its own, so that it can't collide with another library's module map.
cp "$tmp/oml_client_ffiFFI.modulemap" "$headers/module.modulemap"

set --
for triple in aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin; do
    (cd "$rust" && cargo build --locked --release -p oml-client-ffi --target "$triple")
    set -- "$@" -library "$target/$triple/release/liboml_client_ffi.a" -headers "$here/build/headers"
done
xcodebuild -create-xcframework "$@" -output "$here/build/OmlClientFFI.xcframework"
rm -rf "$here/build/headers"
echo "built: build/OmlClientFFI.xcframework and Sources/OpenModelLink/Generated"
