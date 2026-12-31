# Open Model Link for Swift

A Swift package for an iOS or macOS app that uses a model on another device through Open Model Link. It is the Rust client [`oml-client-ffi`](../rust/oml-client-ffi/) with its generated Swift interface, built for iOS devices, the iOS Simulator and macOS.

This is a draft, like the standard. Nothing is published: you build the package from this repository.

## Build

Needs a Mac with Apple silicon, Xcode, and Rust with three targets:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin
./build.sh
```

`build.sh` writes two things that are not kept in the repository:

- `build/OmlClientFFI.xcframework`: the Rust library for iOS devices, the iOS Simulator and macOS (Apple silicon only);
- `Sources/OpenModelLink/Generated/oml_client_ffi.swift`: the interface, written by UniFFI.

Then add the folder to your app as a local package (in Xcode: File › Add Package Dependencies › Add Local), or in a `Package.swift`:

```swift
.package(path: "../open-model-link/swift")
```

Build again after you update the repository: the library and the Swift file must come from the same source.

## Use

```swift
import OpenModelLink

let key = generateKey()   // 32 bytes: store them, see below
let client = try await OmlClient.start(secretKey: key)
```

Pairing, calls and a streamed chat are shown in [`Use.swift`](../rust/oml-client-ffi/examples/Use.swift). What an app must do itself is listed in [Bindings for Swift and Kotlin](../rust/README.md#bindings-for-swift-and-kotlin): keep the key, confirm the host's name, show the check phrase, stop on a lost grant.

**The key is yours to keep.** The package stores nothing. Keep the key in a Keychain item that is for this device only and not synchronised. Code for that is not in the package yet: it can only be tested inside an app, and comes with the example app.

## Test

```sh
swift test                         # on the Mac
xcodebuild test -scheme OpenModelLink \
    -destination 'platform=iOS Simulator,name=iPhone 17 Pro'
```

The tests check that the library links and runs under Swift on each platform: a key is made, a bad offer and a bad key are refused, a client starts and closes. They don't need a host. Nothing here pairs with a host or streams a chat yet: that is tested in Rust, and a run in the Simulator against the reference host is later work.

## Licence

Apache-2.0, like the rest of the repository. The generated Swift file contains template code of [UniFFI](https://github.com/mozilla/uniffi-rs) (MPL-2.0), so treat that file as Apache-2.0 AND MPL-2.0, don't edit it by hand, and list UniFFI and where its source is in your app's third-party notices. The built library also contains the Rust crates listed in [`rust/Cargo.lock`](../rust/Cargo.lock), under their own licences.
