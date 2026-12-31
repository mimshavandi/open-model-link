# Open Model Link

**Status: v0.1 draft.** Not stable, not implemented anywhere yet, and expected to change. Comments are welcome as issues.

Open Model Link is a protocol that **connects phones and other devices to inference engines over Wi-Fi or the internet**. In this specification the inference engine's side is called the **host**. An app on your phone, tablet or laptop uses the models running on your own computer: you pair the app with the runtime that hosts your models, approve what it may use, and can take that approval back at any time.

```
  Phone or laptop                                   Your computer
 ┌──────────────────┐                             ┌────────────────────────┐
 │ App              │   1. pair: scan QR code     │ Host (a model runtime) │
 │  manifest:       │ ──────────────────────────▶ │  you approve the app   │
 │  - chat          │      check phrase, consent  │  and pick its models   │
 │  - embeddings    │                             │                        │
 │                  │   2. requests over QUIC,    │  queue ─▶ your models  │
 │                  │ ◀═════════════════════════▶ │  per-app limits        │
 └──────────────────┘   dialled by key; direct on └────────────────────────┘
                        the same network, or via
                        an optional relay
```

## Why

- **Bigger models than a phone can run.** A phone has too little memory and power to run large models well. A desktop or home server can, and Open Model Link lets the phone use them, at home or away, with no per-request fee.
- **Every capability, one way.** Chat, embeddings, vision, speech, images and long jobs all go over the same pairing, grants and transport. None of them is a special case.
- **Your models, any app.** If you already run models at home, any app that supports Open Model Link can use them, not only apps from your runtime's vendor.
- **One integration for app developers.** Support "use the models on your own computer" once, instead of once per runtime.
- **Consent per app.** Each app gets a separate grant, limited to the capabilities it declared and the models you picked. It never sees your chats, memory, files or keys.

## How it works

| Part | In short | Spec |
|---|---|---|
| Roles | An **app** uses models; a **host** is the runtime on your computer that serves them. | [00-overview](spec/00-overview.md) |
| Pairing | QR code (or offer text to paste) with a one-time secret, a short check phrase on both screens, keys on both sides. No accounts. The app gets a **grant** you can revoke at any time. | [01-pairing](spec/01-pairing.md) |
| Transport | [iroh](https://github.com/n0-computer/iroh): QUIC, endpoints dialled by public key. On the same network it must work with no relay or outside server. Relays are optional. | [02-transport](spec/02-transport.md) |
| Manifest | The app declares the capabilities it needs (chat, vision and embeddings; speech, images and long-running jobs) with constraints. You see only matching models. Nothing outside the manifest, and no model downloads because an app asked. | [03-manifest](spec/03-manifest.md) |
| API | An OpenAI-compatible chat subset and embeddings, capability discovery with each model's fit for your machine, speech, images and jobs. | [04-api](spec/04-api.md) |
| Jobs and queue | Long work split into saved segments, with progress, cancel and results. Queue position, wait estimates (or none, when the host can't tell), per-app limits, typed errors. | [05-jobs-and-queue](spec/05-jobs-and-queue.md) |
| Security and privacy | Threat model, and what a host may and may not do with an app's data. | [06-security-and-privacy](spec/06-security-and-privacy.md) |
| Conformance | Profiles: Core, Chat, Audio, Jobs, Media, and the optional Compatibility profile. | [07-conformance](spec/07-conformance.md) |
| Open questions | Six open questions, each with its own issue: relay discovery away from home, plain HTTPS on the local network, versioning, job notifications and verifying app developers, plus one capability-specific question on the audio profile. | [08-open-questions](spec/08-open-questions.md) |
| Compatibility profile | Optional. Existing programs that speak an OpenAI- or Ollama-compatible HTTP API use the host with a key you issue on it, list and revoke. On the same computer, and on the local network where the host offers it; never exposed to the internet. | [09-compatibility-profile](spec/09-compatibility-profile.md) |

Machine-readable: [schemas/manifest.schema.json](schemas/manifest.schema.json) (JSON Schema 2020-12) and [schemas/openapi.yaml](schemas/openapi.yaml) (OpenAPI 3.1).

## Implementations

- **Almend**, a desktop AI app, is planned as the first host. It has not been built yet.
- Any other runtime can implement the host side; an app of any kind can implement the app side. The specification has no business terms, and who runs a relay is up to each implementation.

## Roadmap

The specification comes first. Code follows, in this order:

1. **A Rust core crate** for the protocol, pairing and transport, with [UniFFI](https://github.com/mozilla/uniffi-rs) (MPL-2.0) bindings for a **Swift package**, **Kotlin/Android** and **Python**. TypeScript later. Started: [rust/](rust/README.md) has `oml-proto` (the protocol rules that need no network), `oml-transport`, `oml-client` (the app side) and an example command-line client.
2. **A Rust host crate** that runtimes embed to become hosts. Started: `oml-host` has pairing, grants, revocation and the Core endpoints, and `oml-ref-host` is a reference host for the terminal that claims the Core profile.
3. **An adapter** that puts Open Model Link in front of an existing runtime with an OpenAI-compatible server, such as [Ollama](https://github.com/ollama/ollama) (MIT) or [llama.cpp](https://github.com/ggml-org/llama.cpp)'s server (MIT).
4. **A conformance test suite.** A first version is in [conformance/](conformance/README.md); it covers part of the Core and Chat profiles.

No packages have been published or names reserved in any package registry.

## Status and governance

v0.1 is a draft by a single maintainer. The intent is to move the specification to a neutral foundation once there are other implementers. See [GOVERNANCE.md](GOVERNANCE.md), [CONTRIBUTING.md](CONTRIBUTING.md) and [CHANGELOG.md](CHANGELOG.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## Licence

Everything in this repository, the specification text included, is licensed under the [Apache License 2.0](LICENSE). The licence includes a patent grant from each contributor (section 3), which is why it was chosen for a standard.
