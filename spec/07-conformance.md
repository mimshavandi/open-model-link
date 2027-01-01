# 7. Conformance

> **Status: v0.1 draft.** A draft can't be conformed to in a lasting way: an implementation can say it implements "Open Model Link v0.1 draft" and should expect changes before 1.0.

## 7.1 Profiles

An implementation claims one role (host or app) and one or more profiles.

| Profile | Host must | App must |
|---|---|---|
| **Core** (required) | Pairing ([01](01-pairing.md)) with offer, proof, check phrase, approval screen and grant; revocation; the transport ([02](02-transport.md)) including the same-network path with no relay or outside server; manifest checks on every request ([03](03-manifest.md)); `GET /oml/v0/host`, `/grant`, `/capabilities`, `/v1/models`, `/oml/v0/queue`; the error types in [04-api.md §4.9](04-api.md#49-errors); the security rules in [06](06-security-and-privacy.md); at least one capability type. | Pair with an offer scanned or pasted into the app; confirm the host with the user before connecting; show the check phrase only after the host's nonce arrives; keep its key device-only; follow the rules on outside services ([02-transport.md §2.5](02-transport.md#25-rules-on-outside-services-for-both-roles)); send no 0-RTT data; send a manifest; ignore response fields it doesn't know and handle an error type it doesn't know by its HTTP status ([04-api.md §4.1](04-api.md#41-shape)); handle `capability_missing`, `outside_grant`, `consent_required`, `grant_revoked`, `rate_limited` and `queue_busy` with a message to the person. |
| **Chat** | `chat` (and optionally `vision`, `embeddings`) per [04-api.md §4.5–4.6](04-api.md#45-chat-openai-compatible-subset), including streaming. | |
| **Audio** | At least one of `speech-to-text`, `text-to-speech`, `voice-clone` per [04-api.md §4.7](04-api.md#47-audio). | |
| **Jobs** | `long-render` per [05-jobs-and-queue.md](05-jobs-and-queue.md): segments saved before `done`, cancel, events, results with stated retention, estimates marked `measured` or `rough` (`null` when unknown), per-app limits. Optionally, the wake hook ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)). | Tolerate disconnects and fetch results later; handle `paused` states. |
| **Media** | `image` and/or `music`. | |
| **Compatibility** (optional) | A plain HTTP listener for existing programs, with client keys issued on the host, listed and revocable, per [09-compatibility-profile.md](09-compatibility-profile.md). | – (clients are existing programs, not apps) |

A host lists the profiles it implements in `GET /oml/v0/host`.

## 7.2 Requirements that are easy to miss

A conforming host:

1. works end to end on a local network with relays and outside address lookup turned off, and uses neither, nor router port mapping, unless the user turned them on;
2. never downloads or enables a model because an app asked;
3. shows only matching models at pairing, and never a `too_large` one;
4. refuses unknown request fields with `unsupported_parameter` instead of ignoring them, and lists in `features` only what it accepts and accepts what it lists there ([04-api.md §4.3](04-api.md#43-host-information));
5. when the request sent `OML-Max-Wait`, answers `queue_busy` at once if its wait estimate exceeds it, or if it has no estimate and the work would not start at once;
6. sends `null`, not a made-up number, when it has no wait estimate;
7. deletes an app's results and voices when its grant ends;
8. keeps the user's own data out of every app's reach;
9. if it implements the wake hook, sends wake-ups only to public addresses over `https` without following redirects, with the fixed body and nothing more, and sends none after the grant ends or the hook is turned off ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)).

## 7.3 Test suite

A first version of a conformance test suite is in [conformance/](../conformance/README.md). It checks:

- manifests against the schema and the rules in [03-manifest.md §3.1](03-manifest.md#31-what-the-manifest-is) that the schema can't express, and that [schemas/openapi.yaml](../schemas/openapi.yaml) and the JSON examples in this specification agree;
- part of the Core and Chat profiles against a running host: the read endpoints, the error shape and types of [04-api.md §4.9](04-api.md#49-errors), grant checks, revocation, chat completions with streaming, embeddings, and requirements 4, 5 and 6 of §7.2 (for `features`, the request fields of chat, embeddings and long-render; constraints only by name).

The suite reaches the host through a loopback test binding that a host offers only in an explicit test mode. That binding is not part of the protocol. So pairing, the check phrase, the transport, relays and the user interface are not tested, nor are requirements 1, 2, 3, 7, 8 and 9 of §7.2, nor the Audio, Jobs and Media profiles beyond a few checks. Those remain self-declared. The suite's README lists what it covers, section by section.

**Time bounds.** A test can't check a requirement with no bound. So a conformance run reads "at once" ([00-overview.md §0.6](00-overview.md#06-requirement-words)) as:

- `queue_busy` within 2 seconds of the request;
- after a grant ends, waiting requests answered `grant_revoked` within 5 seconds, and its connections closed within the same time.

These are the suite's bounds, not protocol requirements. They can change without a change to the protocol.

**A released or production host MUST NOT ship, enable or expose the loopback test binding or its test-mode controls (`/oml-test/v0/`).** The binding's `OML-Test-App` header is only an assertion, so anyone on the same computer could act as any app. The suite's stub host is not a host, and real apps must never be able to reach it.
