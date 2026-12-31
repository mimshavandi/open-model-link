#!/bin/sh
# oml-client-ffi may only deny `unsafe`, not forbid it, because the code UniFFI generates
# uses it (see the crate's Cargo.toml). This fails if `unsafe` is written by hand anywhere
# in the crate's own source, or if the lint is allowed there. Run it from rust/.
set -eu
found=$(grep -rnE '\bunsafe[[:space:]]*(\{|fn|impl|trait|extern)|allow\(unsafe_code\)|unsafe\(' \
    oml-client-ffi/src oml-client-ffi/tests || true)
if [ -n "$found" ]; then
    echo "unsafe code in oml-client-ffi:"
    echo "$found"
    exit 1
fi
echo "no hand-written unsafe in oml-client-ffi"
