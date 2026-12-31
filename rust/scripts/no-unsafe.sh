#!/bin/sh
# oml-client-ffi may only deny `unsafe`, not forbid it, because the code UniFFI generates
# uses it (see the crate's Cargo.toml). This is the backstop for that lint. It fails if:
#   - the crate's Cargo.toml no longer says `unsafe_code = "deny"`;
#   - the lint is named anywhere in the crate's Rust files other than to forbid it (which
#     is how it would be allowed for a piece of code);
#   - the word `unsafe` is in any Rust file of the crate outside a `//` comment line.
# Run it from rust/.
set -eu
crate=oml-client-ffi
[ -f "$crate/Cargo.toml" ] && [ -d "$crate/src" ] || {
    echo "run this from rust/: $crate was not found"
    exit 1
}
grep -q '^unsafe_code = "deny"$' "$crate/Cargo.toml" || {
    echo "$crate/Cargo.toml must say: unsafe_code = \"deny\""
    exit 1
}
files=$(find "$crate" -name '*.rs')
[ -n "$files" ] || { echo "no Rust files found in $crate"; exit 1; }
status=0
# shellcheck disable=SC2086
found=$(grep -nE '(^|[^[:alnum:]_])unsafe([^[:alnum:]_]|$)|unsafe_code' $files |
    grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' |
    grep -vE '^[^:]+:[0-9]+:#!\[forbid\(unsafe_code\)\]$') || status=$?
# grep says 1 for "nothing found" and more for a failure.
[ "$status" -le 1 ] || { echo "the search failed"; exit 1; }
if [ -n "$found" ]; then
    echo "unsafe code, or a change to the lint, in $crate:"
    echo "$found"
    exit 1
fi
echo "no hand-written unsafe in $crate"
