# Open Model Link for Swift

A Swift package for an iOS or macOS app that uses a model on another device through Open Model Link. It is the Rust client [`oml-client-ffi`](../rust/oml-client-ffi/) with its generated Swift interface, built for iOS devices, the iOS Simulator and macOS, and a small `KeyStore` that keeps the app's key in the Keychain. [`Example/`](Example/) is an iPhone app that pairs with a host and chats.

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

// One key for each host, kept on this device.
let keys = KeyStore(service: "com.example.app.oml", account: "my-host")
let client = try await OmlClient.start(secretKey: try keys.loadOrCreate())
```

Pairing and a streamed chat are shown in the example app's [`Session.swift`](Example/OmlExample/Session.swift). What an app must do itself is listed in [Bindings for Swift and Kotlin](../rust/README.md#bindings-for-swift-and-kotlin): confirm the host's name, show the check phrase, save the host's id and addresses, stop on a lost grant.

### The key

`KeyStore` stores the 32-byte key as a Keychain item that:

- stays on this device: it is not synchronised, and a backup restored on another device does not contain it;
- can be read only while the device is unlocked. An app that must reach its host while the device is locked needs a different rule and its own storage code.

It uses the data protection Keychain. Every iOS app has it. A macOS app has it only with a Keychain access group in its entitlements; without one every call throws, and nothing is written to the login keychain instead.

### Several hosts

`PairedHosts` keeps a key for each host in the Keychain and their ids and addresses in a file that is excluded from backup, and pairs and chats by host id. A kept connection that turns out to be over is replaced by a new one, once; a cut-off answer comes back with what arrived. Its values are plain, so a bridge to another language can sit on it: the [React Native module](../react-native/README.md) does.

## The example app

[`Example/OmlExample.xcodeproj`](Example/) is a small iPhone app: paste the offer a host shows, confirm the host's name (labelled as not verified), compare the check phrase, then chat with a streamed answer. "Forget host" drops the host and the key from the device, and says so if the key could not be removed. It saves the host's id and addresses in a file and the key in the Keychain. Run `./build.sh` before you open it.

To try it against the [reference host](../rust/README.md#the-reference-host) on the same Mac, start the host with `--listen 127.0.0.1:<port>` and a model server, and run the app in the Simulator, which shares the Mac's network.

### What it shows for a phone

- **Leaving the app and coming back.** iOS suspends an app in the background, and its connection ends after about half a minute of silence. On the next message the example gets `ConnectionLost`, makes a new client and connection, and sends again. It does the same once when a kept connection was closed by the host, so that a restarted host is not taken for a revoked pairing. An answer that was arriving when the app was suspended stays on screen, marked as not complete.
- **A host that can't be reached.** A refused local-network permission has no error of its own: it looks like a host that is not there. The example says both, names the place in Settings, and offers a button that opens the app's settings.

## Test

```sh
swift test                         # on the Mac
xcodebuild test -scheme OpenModelLink \
    -destination 'platform=iOS Simulator,name=iPhone 17 Pro'
python3 Example/run-in-simulator.py 'platform=iOS Simulator,name=iPhone 17 Pro'
```

The first two check that the library links and runs under Swift: a key is made, a bad offer and a bad key are refused, a client starts and closes, and the key store refuses a key of the wrong length. They need no host.

The third runs the example app's tests in the Simulator. Those test the key store and `PairedHosts` against a real Keychain, which only a test inside an app can use, and pair with three reference hosts on the Mac: once through the plain interface and once through `PairedHosts`, each with a streamed chat answer, and once with a key that cannot be kept, after which the host must list no app. The script plays the parts the test can't: a model server that streams a fixed answer, the reference host on `127.0.0.1` with a state folder that is deleted afterwards, and the person at the host, who types the check phrase only if the app shows the same one. CI builds the example app and its tests but does not run them in a simulator.

## Licence

Apache-2.0, like the rest of the repository. The generated Swift file contains template code of [UniFFI](https://github.com/mozilla/uniffi-rs) (MPL-2.0), so treat that file as Apache-2.0 AND MPL-2.0, don't edit it by hand, and list UniFFI and where its source is in your app's third-party notices. The built library also contains the Rust crates listed in [`rust/Cargo.lock`](../rust/Cargo.lock), under their own licences.
