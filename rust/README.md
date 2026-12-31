# Rust crates

Rust implementations of [Open Model Link](../README.md), licensed under the [Apache License 2.0](../LICENSE) like the rest of this repository. They follow the [specification](../spec/); where they disagree, the specification wins and the difference is a bug. Nothing is published to a package registry.

| Crate | What it holds |
|---|---|
| [`oml-proto`](oml-proto/) | The rules that need no network: the pairing offer (spec 01 §1.2), the proof, check phrase and manifest digest (01 §1.3, §1.5), I-JSON parsing and the manifest checks (03 §3.1, §3.2), the API error types and order of checks (04 §4.9), and cleaning declared text before it is shown (01 §1.4). |

The transport, a host library, a reference host that forwards to a local OpenAI-compatible server, and an example client follow.

## Checks

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # licences, advisories and sources (deny.toml)
```

The tests read the conformance suite's manifest fixtures and the pairing test vectors in [conformance/fixtures/](../conformance/fixtures/), so both implementations are checked against the same data.
