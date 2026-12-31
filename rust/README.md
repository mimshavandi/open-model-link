# Rust crates

Rust implementations of [Open Model Link](../README.md), licensed under the [Apache License 2.0](../LICENSE) like the rest of this repository. They follow the [specification](../spec/); where they disagree, the specification wins and the difference is a bug. Nothing is published to a package registry.

| Crate | What it holds |
|---|---|
| [`oml-proto`](oml-proto/) | The rules that need no network: the pairing offer (spec 01 §1.2), the proof, check phrase and manifest digest (01 §1.3, §1.5), I-JSON parsing and the manifest checks (03 §3.1, §3.2), the API error types and order of checks (04 §4.9), and cleaning declared text before it is shown (01 §1.4). |
| [`oml-transport`](oml-transport/) | The transport (spec 02): an [iroh](https://github.com/n0-computer/iroh) endpoint for a host or an app, dialling by endpoint id with ALPN `oml/0.1`, and one HTTP/1.1 exchange per QUIC stream for both sides, with streamed bodies and cancelling by closing the stream. |
| [`oml-client`](oml-client/) | The app side: connect to a host, the pairing calls with the check phrase, JSON calls, a streamed chat with queue feedback, typed errors, and timings for every exchange. |
| [`oml-cli`](oml-cli/) | `oml`, an example client for the terminal: `oml pair` and `oml get`. |
| [`oml-host`](oml-host/) | The host side, for a runtime to embed: pairing with its checks and rate limits, grants, revocation and the Core endpoints (07 §7.1) as a state machine with no network in it, and a server that runs it over the transport with limits on connections, requests and time. |
| [`oml-ref-host`](oml-ref-host/) | `oml-ref-host`, a reference host for the terminal: pairing offers as a QR code and text, the approval screen (01 §1.4), grants in a file, `list` and `revoke`. It claims the Core profile only: it serves no model yet. |

Chat, forwarded to a local OpenAI-compatible server, follows.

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
cargo run -p oml-cli -- get /oml/v0/capabilities
```

`oml pair`:

- reads the offer from standard input or a file, never from the command line: it holds a one-time secret, and other programs on the computer can read command lines;
- warns that the offer came as text, shows the host's name (not verified) and id, and asks before it sends anything (spec 01 §1.2);
- takes the answer only from a terminal. When standard input is not one, it stops before it reads anything: text from a pipe is not a person checking the host. `--assume-yes` skips the question and lets the offer come through a pipe; it is for scripted tests only;
- refuses an offer that has expired, or whose expiry is more than an hour ahead (a host sets it at most 10 minutes ahead; the rest is room for clocks that disagree);
- shows the check phrase and waits for the host's decision, at most until five minutes after the offer's expiry (01 §1.3).

It keeps the app key and the paired host in a state folder (`.oml`, or `--state <folder>`), which it creates for its owner only, with owner-only files, on Unix; an existing folder that other users can open is refused. On Windows they have the parent folder's permissions. A real app keeps its key in the system's key store instead. The offer text is read into a buffer that is cleared after use, straight from the file or from standard input with no other buffer in between. What the host sends is printed with control and invisible characters removed.

## The reference host

```sh
cd rust
cargo run -p oml-ref-host -- pair --listen 192.168.1.20:4433   # an address of this computer
cargo run -p oml-ref-host -- list
cargo run -p oml-ref-host -- revoke <app id>
```

`--listen` names each local address the host listens on; it listens nowhere else, uses no relay, publishes no address and opens no port on the router (02 §2.5). The offer carries those addresses.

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

### Test mode

`oml-ref-host test-mode --grants <fixture> --port <port>` serves the conformance suite's [loopback test binding](../conformance/README.md#the-loopback-test-binding) and its `revoke` control. **It is for testing only**: any program on the computer can act as any app. It exists only in a build with the `test-binding` feature, and a release build with that feature does not compile. The mode shares nothing with a real run: no iroh endpoint, no state folder, no pairing, only the grants of the fixture, on `127.0.0.1` or `::1`.

```sh
cargo build -p oml-ref-host --features test-binding
target/debug/oml-ref-host test-mode --grants ../conformance/fixtures/grants.json --port 8765 &
(cd ../conformance && python -m pytest tests/host --host-url http://127.0.0.1:8765 --grants fixtures/grants.json)
```

CI runs exactly this ([the workflow](../.github/workflows/rust.yml)). The host claims only Core, so the suite skips its Chat checks.

## Limits of the host

The server in `oml-host` (`ServeLimits`): at most 32 connections, 4 from one app and 8 from apps with no grant, so apps that only come to pair can't take the places of paired ones. An app holds one of those 8 places only while it has no grant, and its connection is closed after 10 seconds unless a pairing request of its own is waiting for the user. 8 requests at once on a connection, 10 seconds for a handshake and 30 for a request from its first byte to the end of its answer.

Who asks and for what decides how much of a body is read, before any of it is: 64 KiB on the pairing path, the host's limit for an app with a grant, and nothing for anyone else. One byte more is read to tell a body that is too large, and no further.

An app with no grant, no unused offer to answer and no pending request is closed without an answer (02 §2.6). An offer that was used or has expired admits nobody. An offer is valid for 10 minutes at most, whatever the program asks for. When a grant ends, the app gets `grant_revoked` and its connections close.

When the server changes the state itself (an app ends its grant, or a grant runs out), it calls the program to save, one call at a time, off the async tasks, and answers the request only when the call returns.

## Waiting

The client never waits longer than its limits without progress. Its defaults (`oml_client::Timeouts`): 10 seconds to connect, 30 seconds for a response to start, 60 seconds idle. In a chat stream:

- The response must start within the response time plus the chat's `max_wait` (at most an hour), because waiting in the host's queue is not silence.
- The first chunk with content must arrive within `max_wait`, the response time and one idle time, counted together from sending the request, whatever else the host sends. Without `max_wait`, the one-hour cap stands in for it, so queue feedback can keep a request alive for about an hour.
- After that, the stream never goes longer than the idle time without progress. Progress is a chunk with content (text or another filled field in a `delta`, a `finish_reason`, or `usage`), or queue feedback while the request is still queued. Empty chunks and other comment lines are not progress.

What is not bounded by default: a host that keeps sending content. Ending a long answer is the app's choice; `Timeouts::chat_total` sets a limit on a whole chat for an app that wants one.

The host side's own time limits come with the host crate.

The build is checked with Rust 1.91, the minimum, and tested with the pinned toolchain in [the workflow](../.github/workflows/rust.yml).

## Checks

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # licences, advisories and sources (deny.toml)
```

The transport, client and host tests run two iroh endpoints in one process on loopback, and one test runs the reference host program itself and pairs with it. The other tests read the conformance suite's manifest fixtures and the pairing test vectors in [conformance/fixtures/](../conformance/fixtures/), so both implementations are checked against the same data.
