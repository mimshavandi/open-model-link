//! Writes the Swift and Kotlin files for `oml-client-ffi` from the built library. A build
//! tool, built only with `--features bindgen`; see the crate's README section.

#![forbid(unsafe_code)]

fn main() {
    uniffi::uniffi_bindgen_main();
}
