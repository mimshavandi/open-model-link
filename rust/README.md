# Rust crates

Rust implementations of [Open Model Link](../README.md), licensed under the [Apache License 2.0](../LICENSE) like the rest of this repository. They follow the [specification](../spec/); where they disagree, the specification wins and the difference is a bug. Nothing is published to a package registry.

| Crate | What it holds |
|---|---|
| [`oml-proto`](oml-proto/) | The rules that need no network: the pairing offer (spec 01 §1.2), the proof, check phrase and manifest digest (01 §1.3, §1.5), I-JSON parsing and the manifest checks (03 §3.1, §3.2), the API error types and order of checks (04 §4.9), and cleaning declared text before it is shown (01 §1.4). |
| [`oml-transport`](oml-transport/) | The transport (spec 02): an [iroh](https://github.com/n0-computer/iroh) endpoint for a host or an app, dialling by endpoint id with ALPN `oml/0.1`, and one HTTP/1.1 exchange per QUIC stream for both sides, with streamed bodies and cancelling by closing the stream. |
| [`oml-client`](oml-client/) | The app side: connect to a host, the pairing calls with the check phrase, JSON calls, a streamed chat with queue feedback, typed errors, and timings for every exchange. |
| [`oml-client-ffi`](oml-client-ffi/) | The app side for Swift and Kotlin: `oml-client` behind an interface that [UniFFI](https://github.com/mozilla/uniffi-rs) turns into those languages. See [Bindings for Swift and Kotlin](#bindings-for-swift-and-kotlin). |
| [`oml-cli`](oml-cli/) | `oml`, an example client for the terminal: `oml pair`, `oml models`, `oml chat`, `oml get` and `oml forget`. |
| [`oml-host`](oml-host/) | The host side, for a runtime to embed: pairing with its checks and rate limits, grants, revocation and the Core endpoints (07 §7.1) as a state machine with no network in it; chat and embeddings (04 §4.5, §4.6) checked against the grant, with a queue, the app's request limits, streaming and cancelling, in front of a model server the runtime supplies (`Backend`); and a server that runs it all over the transport with limits on connections, requests and time. |
| [`oml-ref-host`](oml-ref-host/) | `oml-ref-host`, a reference host for the terminal: pairing offers as a QR code and text, the approval screen (01 §1.4), grants in a file, `list` and `revoke`. With `--upstream` it serves chat and embeddings through an OpenAI-compatible model server on the same computer, and claims the Chat profile. |

## What the transport leaves off

These crates work on the same network only (spec 02 §2.5 lets a host do so). An endpoint they start:

- uses no relay, and refuses an offer that can only be reached through one;
- publishes its address nowhere and looks addresses up nowhere: it dials the addresses in the offer, or the ones saved at pairing;
- never asks the router to open a port. iroh is built without its port-mapping feature, so the code isn't in the build;
- never sends 0-RTT data (02 §2.1).

## The example client

```sh
cd rust
cargo run -p oml-cli -- pair --manifest my-app.json     # then paste the offer text
cargo run -p oml-cli -- pair --manifest my-app.json --offer-file offer.txt
cargo run -p oml-cli -- models
cargo run -p oml-cli -- chat                            # or: chat --model <id> --max-wait 30
cargo run -p oml-cli -- get /oml/v0/capabilities
cargo run -p oml-cli -- forget
```

`oml pair`:

- reads the offer from standard input or a file, never from the command line: it holds a one-time secret, and other programs on the computer can read command lines;
- warns that the offer came as text, shows the host's name (not verified) and id, and asks before it sends anything (spec 01 §1.2);
- takes the answer only from a terminal. When standard input is not one, it stops before it reads anything: text from a pipe is not a person checking the host. `--assume-yes` skips the question and lets the offer come through a pipe; it is for scripted tests only;
- refuses an offer that has expired, or whose expiry is more than an hour ahead (a host sets it at most 10 minutes ahead; the rest is room for clocks that disagree);
- shows the check phrase and waits for the host's decision, at most until five minutes after the offer's expiry (01 §1.3).

`oml models` lists each capability of the grant with its state and its models. `oml chat` is a conversation with streaming: type a message and press Enter, and an empty line stops it. `--model` takes a capability id of the manifest or a model id the grant allows; without it the grant's first chat capability is used. While a request waits in the host's queue, the client says so. With `--max-wait <seconds>` the host refuses at once a request that would wait longer. Stopping the program in the middle of an answer cancels the work on the host. The host's errors are told in plain words, and the conversation goes on after all of them but one:

| Error | What the client says |
|---|---|
| `capability_missing` | The host has no model for the capability yet: choose one on the host and send the message again. |
| `outside_grant` | The grant doesn't cover the request; to use more, pair again with a manifest that asks for it. |
| `consent_required` | The host needs its user's consent first. |
| `rate_limited` | Which limit of the grant was reached, and when to try again if the host says. |
| `queue_busy` | How much work is ahead and how long the wait is, if the host knows. |
| `grant_revoked`, or a connection closed without an answer | The app is no longer paired: run `oml pair` again. The chat ends. |

`oml forget` drops the paired host and its grant from this computer, and keeps the key. It tells the host nothing: the host lists the app until its user revokes it there.

It keeps the app key and the paired host in a state folder (`.oml`, or `--state <folder>`), which it creates for its owner only, with owner-only files, on Unix; an existing folder that other users can open is refused. On Windows they have the parent folder's permissions. A real app keeps its key in the system's key store instead. The offer text is read into a buffer that is cleared after use, straight from the file or from standard input with no other buffer in between. What the host sends is printed with control and invisible characters removed; a model's answer keeps its line breaks.

## Bindings for Swift and Kotlin

`oml-client-ffi` is the client for a phone app. Its interface is small: `generateKey`, `parseOffer`, and the objects `OmlClient` (pair, connect), `Pairing` (the check phrase, wait for the person), `HostLink` (any call, a streamed chat) and `ChatAnswer` (next event, cancel, timings). JSON crosses as text. [`examples/Use.swift`](oml-client-ffi/examples/Use.swift) shows pairing and a chat.

```sh
cd rust
cargo build -p oml-client-ffi --features bindgen
target/debug/uniffi-bindgen generate --library target/debug/liboml_client_ffi.dylib \
    --language swift --language kotlin --out-dir bindings   # .so on Linux
```

What an app must do itself:

- **Keep the key.** `generateKey` returns 32 bytes; the library holds them in memory only while a client lives and stores nothing. Store the key where it never leaves the device: on iOS a Keychain item that is for this device only and not synchronised, on Android a key wrapped by the Keystore, and outside any backup. One key pairs with one host.
- **Confirm the host's name.** `parseOffer` gives the name with control and direction-override characters removed. It is not verified: show it labelled so, and ask before `pair`.
- **Show the check phrase** from `Pairing.phrase` until `wait` returns, so the person can compare it with the one on the host.
- **Save the host's id and addresses** after pairing, for `connect`.
- **Close the client** with `close` when done with it, and **limit a long answer**: `chat` takes a limit on a whole answer in milliseconds; without one, a host that keeps sending text is not stopped.
- **Treat text from the host as text from outside.** Error messages are cleaned and cut before they reach the app; an answer's text and an error's details are passed on as the host sent them.
- **Stop on a lost grant.** When `needsPairingAgain` says yes for an error, don't retry: ask the person to pair again. Judge that on a connection made for the request. A connection kept from earlier may have been closed since, for example when the host was restarted: connect again once, and act on what that connection says.
- **Connect again after `ConnectionLost`.** A phone suspends an app in the background, and a connection that sees nothing for about half a minute ends. A chat sent on a kept connection whose host is gone (restarted, asleep, off the network) ends sooner. The host's QUIC stack acknowledges packets without waiting for the host's program, so when nothing at all comes back within 3 seconds of sending, or six retransmit timeouts on a slow link (`oml_transport::probe_wait`), the client closes the connection. This applies only on a connection that has carried a request before, never to pairing. On a very lossy link it can fire although the host has the request; sending again then reaches the host twice, and the host stops the first one when the close arrives. Either way the call fails with `ConnectionLost`, which says nothing about the pairing: make a new connection and send again, at most once. The host may have received the first request before the connection ended, so do this only for a request that may run twice, like a chat. An answer that was arriving at that moment ends with `CutOff` or `TimedOut`; keep what arrived and say that it is not complete. `ConnectionLost` is a new case of `ClientError` in the Rust crate and of `OmlError` in the bindings: code that matches every case needs one more arm.

For a Swift app there is a package: [`swift/`](../swift/README.md) builds this crate for iOS devices, the iOS Simulator and macOS, wraps it with the generated interface, adds a store for the key in the Keychain, and has an example iPhone app. For a React Native app built with Expo there is a module over that package, for iOS only: [`react-native/`](../react-native/README.md). What this is not yet: an Android library. The crate builds as a dynamic library (`cdylib`) for Android; packaging that is later work.

**Licence of the bindings.** `oml-client-ffi` uses [UniFFI](https://github.com/mozilla/uniffi-rs) (MPL-2.0) unchanged. The generated Swift and Kotlin files contain UniFFI's template code, so treat them as Apache-2.0 AND MPL-2.0. They are not kept in this repository. Don't edit them by hand: generate them again, and note that UniFFI 0.32.2 wrote them. An app that ships the library or the bindings lists UniFFI (MPL-2.0) and where its source is in its third-party notices.

`scripts/check-swift-bindings.sh` writes the Swift bindings and checks that they compile together with the example. `scripts/no-unsafe.sh` checks that no `unsafe` is written by hand in the crate: it is the one crate that can only deny the lint instead of forbidding it, because UniFFI's generated code uses `unsafe`.

## The reference host

```sh
cd rust
cargo run -p oml-ref-host -- pair --listen 192.168.1.20:4433   # an address of this computer
cargo run -p oml-ref-host -- pair --listen 192.168.1.20:4433 --upstream http://127.0.0.1:8080
cargo run -p oml-ref-host -- list
cargo run -p oml-ref-host -- revoke <app id>
```

`--listen` names each local address the host listens on; it listens nowhere else, uses no relay, publishes no address and opens no port on the router (02 §2.5). The offer carries those addresses.

Two things on the computer's side can keep a phone from reaching the host, with nothing in the host's output to say so:

- **macOS asks first.** A host started from a terminal or a developer tool can make macOS ask "Allow … to find devices on local networks?". Until that is answered (in the prompt, or under System Settings > Privacy & Security > Local Network), phones on the network cannot reach the host. Pairing then fails on the phone as `unreachable`.
- **A phone's personal hotspot can be IPv6 only.** On such a hotspot the computer's IPv4 address is a translation address (for example `192.0.0.2/32`) that the phone cannot reach. Listen on the computer's global IPv6 address instead, so that the offer carries it: `--listen [2001:db8::20]:4433`. A global IPv6 address can be reached from outside the local network when the router doesn't filter incoming IPv6, so the host then stops being local-only in practice, although it still opens no port itself. Use it only on a network you trust, or after checking the router's firewall, and stop the host afterwards. Pairing still decides who may use the host: an app without a grant gets nothing but the pairing request, which the person on the host has to approve.

`pair` (or `run`, and then typing `pair`) shows a pairing offer as a QR code and as text. It works once and for five minutes. When an app answers it, the host shows the approval screen of 01 §1.4:

- each capability with its purpose, constraints and whether the app requires it, and only the host's models that meet the constraints, with a plain warning for a model that runs elsewhere;
- the limits for the app;
- last, the app's name, developer and purpose, labelled as declared by the app and not verified, then the app id and the check phrase.

A manifest can be 64 KiB, so everything the app declared is cut before it is shown: a name to 80 characters, a purpose or a capability's constraints to 300, an id to 64, each with a note of how many characters are not shown. Control and invisible characters are removed first. At most 12 capabilities are shown, and those not shown can't be approved; at most 8 models are listed for a capability. The host's own lines come last, and again right above the last question, so nothing an app declares can push them off the screen.

The host then asks about each capability, lets you change the two request limits, and last asks you to type the check phrase. Only the phrase approves; anything else refuses. So an approval is always for the request whose phrase is on the screen, which must be the one the app shows. A request is refused if input has ended (the host runs with no terminal) or if nobody answers before the request expires, which is five minutes after its offer does.

While the host runs, type `pair`, `list`, `revoke <app id>`, `save` or `quit`. A revocation closes the app's connections at once and is saved before the next prompt. If the grants file can't be written, the host does not report success: it says that the change holds only while it runs, what a restart would bring back, and to type `save` once the problem is fixed. It repeats that at each prompt, and exits with an error if it stops with the file still behind. `oml-ref-host list` and `oml-ref-host revoke` as commands of their own are for a host that is not running: one program at a time works on a state folder, and a second one is refused.

The state folder (`.oml-host`, or `--state <folder>`) is created for its owner only, with owner-only files, on Unix; an existing folder that other users can open is refused. It holds:

- `key`: the host's long-term key. A real host keeps it in the system's key store;
- `grants.json`: the grants, and for each ended grant the app id and the time and nothing else (01 §1.6);
- `models.json`, which you write: the models the host has, as a JSON array. Without it the host has none, and a capability is approved with no model.

```json
[
  { "id": "small", "name": "Small", "type": "chat", "context_tokens": 8192,
    "languages": ["en"], "tool_calls": false, "json_output": false,
    "runs_on_this_computer": true }
]
```

Only `id` and `type` are required. A property you leave out meets no constraint that needs it.

### Chat through a model server

The host runs no model itself. With `--upstream http://127.0.0.1:<port>` it sends what it accepts to a model server you start on the same computer, one that has OpenAI's `/v1/chat/completions` (and `/v1/embeddings`, if you declare an embeddings model), such as [llama.cpp](https://github.com/ggml-org/llama.cpp)'s `llama-server` or [Ollama](https://github.com/ollama/ollama). Only a loopback address is taken, written as a number: the request goes over plain HTTP, so it must not leave the computer, and a name could resolve to another one.

```sh
llama-server -m model.gguf --host 127.0.0.1 --port 8080
cargo run -p oml-ref-host -- pair --listen 192.168.1.20:4433 --upstream http://127.0.0.1:8080
```

Each `id` in `models.json` is the name the model server knows the model by: it is sent as `model`. For Ollama that is the model's name there, for example `llama3.2`; `llama-server` with one model takes any name. What `models.json` says about a model (`tool_calls`, `json_output`, `context_tokens`) is your statement about it: the host doesn't ask the server.

What the host does with a request:

- checks it against the grant and the specification before the server sees anything, in the order of checks (04 §4.9): the model or capability, the capability's constraints for tools and JSON output, images only for a `vision` capability and only as data, and every field, at every level. A field the specification doesn't list is refused with `unsupported_parameter`, never passed on;
- leaves out the fields the specification says are ignored (`user`, `metadata`, `store`), and sends `developer` messages as `system`;
- runs one request at a time. The others wait in a queue, and apps take turns: the app that had its turn longest ago goes next. A streamed request that asked for queue feedback gets its place in the queue while it waits. The host measures nothing, so it has no estimate of the wait: `estimated_wait_ms` is `null`, and a request with `OML-Max-Wait` that can't start at once gets `queue_busy` at once (05 §5.1);
- counts the app's requests against the grant's limits (`rate_limited`, with the limit's name);
- answers with only the fields the API defines, with the model's id as `model` and an `id` of its own. Whatever else the server adds, such as timings or file names, stays on the host, also inside tool calls. So does its reasoning, where a server sends that apart from the answer;
- cancels the work on the server when the app closes the stream or goes away, when the app's grant ends or runs out, when the server sends nothing for too long, or when an answer takes more than 30 minutes in all. A request still in the queue when its grant ends never reaches the server;
- tells the app only `model_unavailable` or `internal` when the server fails, and prints the server's status for you, on standard error. What the server said is not printed, because a server's error can repeat text of the request. `--show-model-server-errors` prints up to 300 characters of it as well: use it to find a fault, and know that it may show what an app sent.

Embeddings are answered in the model's own size only: `dimensions` with another number is `unsupported_parameter`. The host learns the size from the answer, so that one check comes after the queue, not in its place in the order of checks.

### Test mode

`oml-ref-host test-mode --grants <fixture> --port <port>` serves the conformance suite's [loopback test binding](../conformance/README.md#the-loopback-test-binding) and its `revoke` and `queue-hold` controls. Its model is a made-up one that says the same few words to every request, so the suite checks the host's side of chat and embeddings without a model. **It is for testing only**: any program on the computer can act as any app. It exists only in a build with the `test-binding` feature, and a release build with that feature does not compile. The mode shares nothing with a real run: no iroh endpoint, no state folder, no pairing, only the grants of the fixture, on `127.0.0.1` or `::1`.

```sh
cargo build -p oml-ref-host --features test-binding
target/debug/oml-ref-host test-mode --grants ../conformance/fixtures/grants.json --port 8765 &
(cd ../conformance && python -m pytest tests/host --host-url http://127.0.0.1:8765 --grants fixtures/grants.json)
```

CI runs exactly this ([the workflow](../.github/workflows/rust.yml)). The host claims Core and Chat. The suite skips its checks for the other profiles, and the one for remote image URLs, which needs a `vision` capability in the fixture.

## Limits of the host

The server in `oml-host` (`ServeLimits`): at most 32 connections, 4 from one app and 8 from apps with no grant, so apps that only come to pair can't take the places of paired ones. An app holds one of those 8 places only while it has no grant, and its connection is closed after 10 seconds unless a pairing request of its own is waiting for the user. 8 requests at once on a connection, 10 seconds for a handshake and 30 for a request from its first byte to the end of its answer. A chat or embeddings request the host has accepted runs under its own limits instead (`ChatLimits`): an hour in the queue, 10 minutes for an answer to begin, 2 minutes between two chunks, 30 minutes for a whole answer, streamed or not, and 30 seconds for the app to take a chunk. An app that stops reading is cancelled.

Who asks and for what decides how much of a body is read, before any of it is: 64 KiB on the pairing path, the host's limit for an app with a grant, and nothing for anyone else. One byte more is read to tell a body that is too large, and no further.

An app with no grant, no unused offer to answer and no pending request is closed without an answer (02 §2.6). An offer that was used or has expired admits nobody. An offer is valid for 10 minutes at most, whatever the program asks for. When a grant ends, the app gets `grant_revoked` and its connections close.

When the server changes the state itself (an app ends its grant, or a grant runs out), it calls the program to save, one call at a time, off the async tasks, and answers the request only when the call returns.

## Waiting

The client never waits longer than its limits without progress. Its defaults (`oml_client::Timeouts`): 10 seconds to connect, 30 seconds for a response to start, 60 seconds idle. In a chat stream:

- The response must start within the response time plus the chat's `max_wait` (at most an hour), because waiting in the host's queue is not silence.
- The first chunk with content must arrive within `max_wait`, the response time and one idle time, counted together from sending the request, whatever else the host sends. Without `max_wait`, the one-hour cap stands in for it, so queue feedback can keep a request alive for about an hour.
- After that, the stream never goes longer than the idle time without progress. Progress is a chunk with content (text or another filled field in a `delta`, a `finish_reason`, or `usage`), or queue feedback while the request is still queued. Empty chunks and other comment lines are not progress.

What is not bounded by default: a host that keeps sending content. Ending a long answer is the app's choice; `Timeouts::chat_total` sets a limit on a whole chat for an app that wants one.

The build is checked with Rust 1.91, the minimum, and tested with the pinned toolchain in [the workflow](../.github/workflows/rust.yml).

## Checks

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # licences, advisories and sources (deny.toml)
sh scripts/no-unsafe.sh
sh scripts/check-swift-bindings.sh   # needs a Swift compiler
```

The transport, client and host tests run two iroh endpoints in one process on loopback, one test runs the reference host program itself and pairs with it, and another chats through it with a model server made up for the test. The other tests read the conformance suite's manifest fixtures and the pairing test vectors in [conformance/fixtures/](../conformance/fixtures/), so both implementations are checked against the same data.
