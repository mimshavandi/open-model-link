#!/bin/sh
# Fills ios/vendor with what the pod compiles and links: the Swift package's sources, the
# generated interface, and the Rust library as an xcframework. Run it before `pod install`,
# and again after the Rust or Swift code changes. Needs what ../swift/build.sh needs.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
swift="$here/../swift"

"$swift/build.sh"

rm -rf "$here/ios/vendor"
mkdir -p "$here/ios/vendor"
cp "$swift"/Sources/OpenModelLink/*.swift "$swift"/Sources/OpenModelLink/Generated/*.swift "$here/ios/vendor/"
cp -R "$swift/build/OmlClientFFI.xcframework" "$here/ios/vendor/"
echo "filled: ios/vendor"
