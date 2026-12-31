# Rust crates

Rust implementations of [Open Model Link](../README.md), licensed under the [Apache License 2.0](../LICENSE) like the rest of this repository. They follow the [specification](../spec/); where they disagree, the specification wins and the difference is a bug. Nothing is published to a package registry.

| Crate | What it holds |
|---|---|
| [`oml-proto`](oml-proto/) | The rules that need no network: the pairing offer (spec 01 §1.2), the proof, check phrase and manifest digest (01 §1.3, §1.5), I-JSON parsing and the manifest checks (03 §3.1, §3.2), the API error types and order of checks (04 §4.9), and cleaning declared text before it is shown (01 §1.4). |
| [`oml-transport`](oml-transport/) | The transport (spec 02): an [iroh](https://github.com/n0-computer/iroh) endpoint for a host or an app, dialling by endpoint id with ALPN `oml/0.1`, and one HTTP/1.1 exchange per QUIC stream for both sides, with streamed bodies and cancelling by closing the stream. |
| [`oml-client`](oml-client/) | The app side: connect to a host, the pairing calls with the check phrase, JSON calls, a streamed chat with queue feedback, typed errors, and timings for every exchange. |
| [`oml-cli`](oml-cli/) | `oml`, an example client for the terminal: `oml pair` and `oml get`. |

A host library and a reference host that forwards to a local OpenAI-compatible server follow.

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

The transport and client tests run two iroh endpoints in one process on loopback. The other tests read the conformance suite's manifest fixtures and the pairing test vectors in [conformance/fixtures/](../conformance/fixtures/), so both implementations are checked against the same data.
