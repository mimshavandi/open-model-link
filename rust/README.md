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
cargo run -p oml-cli -- pair 'oml:pair?v=0.1&h=…' --manifest my-app.json
cargo run -p oml-cli -- get /oml/v0/capabilities
```

`oml pair` shows the host's name and id and asks before it sends anything, then shows the check phrase and waits for the host's decision. It keeps the app key and the paired host in a state folder (`.oml`, or `--state <folder>`). The key file is readable by its owner only on Unix; on Windows it has the folder's permissions. A real app keeps its key in the system's key store instead.

## Checks

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # licences, advisories and sources (deny.toml)
```

The transport and client tests run two iroh endpoints in one process on loopback. The other tests read the conformance suite's manifest fixtures and the pairing test vectors in [conformance/fixtures/](../conformance/fixtures/), so both implementations are checked against the same data.
