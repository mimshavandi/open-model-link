# Open Model Link for React Native (Expo), iOS only

An [Expo module](https://docs.expo.dev/modules/overview/) that lets a React Native app pair with an Open Model Link host and chat with it. The native half is Swift over the [Swift package](../swift/README.md); there is no Android half. On Android, on the web and in a build without the module, `isAvailable()` is false and every other call fails with the code `unavailable`.

It is not published. An app uses it from a checkout of this repository at a commit it pins.

**Checked in a real app, not on a device.** The module was linked by local path into an existing Expo SDK 58 / React Native 0.88 app and built for the iOS Simulator (`expo prebuild`, `pod install`, `xcodebuild`). In that app `isAvailable()` was true, and pairing, two chats, `forget` and a refused bad offer ran against a reference host on the same Mac. Not run on a device, where the local-network permission and a suspended app behave differently from the Simulator. This repository has no Expo app of its own, so its automated checks cover `src/` and the Swift layer under the module (`PairedHosts`), not `ios/OmlModule.swift` or the podspec.

## Use

```ts
import oml from 'react-native-oml';

if (!oml.isAvailable()) return;                       // not an iOS build with the module

const offer = oml.parseOffer(scannedText);            // nothing is sent yet
// Show offer.hostName labelled as not verified, and ask before going on.

const pairing = oml.pair(scannedText, manifest, (event) => {
  if (event.state === 'checkPhrase') showPhrase(event.phrase);   // until the next event
  if (event.state === 'paired') remember(event.host.id);
  if (event.state === 'failed') show(event.error);               // refused, expired, cancelled, ...
});
// pairing.cancel() gives up, and tells the host once the host has the request.

const stop = new AbortController();
const answer = await oml.chat(hostId, { model: 'chat', messages }, {
  onDelta: (soFar) => render(soFar),
  maxTotalMs: 600_000,
  signal: stop.signal,
});
if (!answer.complete) markAsNotComplete(answer.problem);

await oml.hosts();          // the paired hosts
await oml.forget(hostId);   // { toldHost }: false when the host could not be reached
```

The whole surface, with what each call does, is in [`src/api.ts`](src/api.ts).

## What the module does so the app doesn't have to

- **The key never reaches JavaScript.** Each host gets its own key, made in Swift when pairing starts and stored only when the host has approved: a Keychain item for this device only, not synchronised, readable while the device is unlocked. No function takes or returns a key, and JavaScript names a host by its id.
- **The list of hosts** (id, name, addresses, dates) is a protected file in the app's Application Support folder, excluded from backup. A host whose key is not on the device, as after a restore on another phone, is not listed. Prompts and answers are not stored.
- **Leaving the app and coming back.** iOS suspends an app in the background and its connection ends. The next `chat` gets a new connection by itself, once. An answer that was arriving comes back with the text so far, `complete: false` and `problem.code` `cut_off` or `timeout`.
- **Pair again only when the host says so.** `error.needsPairingAgain` is true for `grant_revoked`, for a host that closes a connection made for the request, and for `not_paired` (no key for that host on this device). It is never true for `connection_lost`. Nothing is forgotten automatically: the host stays in `hosts()` with `needsPairingAgain: true` until pairing again or a complete chat clears it, so a list of computers can show it and offer to pair again or remove it. Call `forget` when the person has been told.

## Limits

- One pairing at a time, and one chat per host at a time; a second one fails with `invalid_input`.
- Pairing again with a host replaces its key on the device. The host keeps the grant of the old key until its user revokes it there.
- A list of hosts that cannot be read fails every call with `storage`. Nothing is repaired or thrown away automatically. The way back is `forgetAll()`, after the person agreed: it removes the list and every key of the app, and tells no host, so each still lists the app until its user revokes it there. It is refused while a pairing runs or another `forgetAll()` does. Running chats are stopped, and a chat started meanwhile fails with `not_paired`.

## What the app does

- **Ask before pairing**, with the host's name labelled as not verified, and show the check phrase until the pairing ends.
- **Explain the local network.** iOS asks for the local-network permission the first time the app connects. Say why before that moment. A refusal has no error of its own: pairing or a chat fails as `unreachable` after the 10-second connect wait, like a host that is switched off or on another network, and the host sees nothing. So the app's text for `unreachable` names both causes and points to Settings.
- **Keep the screen awake while an answer arrives.** A locked phone suspends the app. The answer then ends only when the phone is unlocked again, with the text so far: usually as `cut_off`, or as `timeout` if `maxWaitMs` or `maxTotalMs` ran out meanwhile, and the host has dropped the connection about 30 seconds after the lock. The next chat connects anew without pairing again. `timings.totalMs` is wall-clock time, so it includes the time the phone was locked.
- **Declare the permission text**: `NSLocalNetworkUsageDescription` in the app's `Info.plist` (in an Expo app, under `ios.infoPlist`).
- **Send again only what may run twice.** After a lost connection the module sends a chat once more; the host may have received the first one.
- **Treat text from the host as text from outside**: answers, error messages and `error.details`.

## Build into an app

1. Check this repository out next to the app, at a pinned commit, and run `react-native/prepare-ios.sh`. It builds the Rust library for iOS devices and the Simulator (see [`../swift/README.md`](../swift/README.md) for what that needs) and fills `ios/vendor`, which is not kept in the repository.
2. Let the app find the module: add the folder that holds this checkout's `react-native` to `expo.autolinking.searchPaths` in the app's `package.json`, or link it into the app's `modules/` folder.
3. `pod install`, then build. Apple silicon Simulators and iOS devices only.

Versions: Expo SDK 58 and React Native 0.88.

## Check

```sh
npm ci
npm run check
```

That type-checks `src/` and runs `test/api.test.ts` under Node with the native module faked. It installs TypeScript and Node's types and nothing of Expo or React Native: `.npmrc` keeps the peer dependencies out.

The Swift layer is tested with the rest of the example app's tests: `python3 ../swift/Example/run-in-simulator.py '<destination>'`.

## Licence

Apache-2.0. The app that ships it also ships the Rust library and UniFFI's generated code: see [the Swift package's note](../swift/README.md#licence).
