# Changelog

All notable changes to the specification are listed here. While it is a draft (0.x), any version may contain breaking changes.

## 0.1 draft (unreleased)

First public draft:

- roles (app, host), pairing with a one-time secret and check phrase, grants and revocation;
- transport over iroh, with a required same-network path and optional relays;
- the app manifest and the starting capability taxonomy;
- the API: an OpenAI-compatible chat subset, embeddings, audio, images, capability discovery with fit, and typed errors;
- jobs and queue semantics;
- security and privacy, conformance profiles and open questions;
- JSON Schema for the manifest and an OpenAPI 3.1 description of the API.
- pairing test vectors (`conformance/fixtures/vectors/pairing.json`) for the offer, the proof, `manifest_digest` and the check phrase, checked by the suite and by the Rust crate.
- a first conformance test suite (`conformance/`): static manifest and schema checks, and part of the Core and Chat profiles against a host in test mode, over a loopback test binding that is not part of the protocol.

Proposed clarifications before release:

- which error answers which refusal: an unknown `model` is `outside_grant` (03 §3.4); JSON formats or tools without the grant's constraint are `outside_grant`, and `n` other than 1 is `unsupported_parameter` (04 §4.5); new types `unknown_endpoint` (404) and `method_not_allowed` (405) for paths and methods a host doesn't serve (04 §4.9).
- errors: the `oml` details and `param` listed for each type are required where the host has them, and a request that breaks several rules gets the error of the first failing check, in a fixed order (04 §4.9). The OpenAPI `ErrorBody` requires the same details.
- validation: "no silent ignoring" applies inside the request objects the spec defines, not inside app-supplied JSON Schemas or `metadata`, and a `null` field counts as absent (04 §4.1); the OpenAPI file describes streamed chunks (`ChatCompletionChunk`, 04 §4.5); `format` is not checked, and `app.url` has a stricter `pattern` (03 §3.1).
- a revoked or ended grant: requests waiting or running when it ends are answered `grant_revoked`, and the host answers `grant_revoked` for at least 24 hours (at most 30 days) after the grant ends (01 §1.6, 02 §2.6).
- what a host reports: `basis` is `null` exactly when the estimate is (05 §5.2.2); `busy` for a host without an estimate, `host_link` left out when the host has none, and what each `fit.rating` means, including `unknown` (04 §4.2).
- asking for each long job: `long_jobs_window` gains `ask` and a list of idle and time windows, `paused_reason` gains `awaiting_approval`, and `options.background` doesn't start a job before the person answers (05 §5.2.1, §5.2.2, §5.4).
- "at once" means without waiting for queued or running work, or for the person on the host (00 §0.6); a conformance run's time bounds are in 07 §7.3.
- `OML-Max-Wait` with no estimate: when the request sent `OML-Max-Wait` and the work would not start at once, the host answers `queue_busy` with `estimated_wait_ms` `null` (05 §5.1, 07 §7.2).
- an `image_url` part sent to a capability that is not `vision` is `outside_grant` (04 §4.5).
- asking for each job: the app learns the person's answer from the job's state, `paused_reason` and, for a later time, `estimate.start_ms` (05 §5.4).
- job events: each event's `data` is JSON, the `Job`, the segment or the job's progress and estimate (05 §5.2.3); the OpenAPI file adds `JobEvent`, `JobSegment`, `JobProgress` and `JobProgressEvent`.
- which error each per-app limit gives: `rate_limited` for the request limits, `queue_full` for `max_queued_jobs`, and `outside_grant` with `oml.limit` for `max_job_segments` and `max_job_hours` (05 §5.4, 04 §4.9).
- only a `done` segment has a result; for another segment or an unknown key the host answers `job_not_found` (05 §5.2.4, 04 §4.9).
- `options.background` when the grant's `long-render` doesn't allow it is `outside_grant` (05 §5.2.1).

Proposed addition before release:

- versions, features and extensions (04 §4.10, the accepted answer to Q4): `MAJOR.MINOR` numbering, with what counts as breaking; the ALPN identifier carries the major version from 1.0 and the whole draft number before it, offered most preferred first (02 §2.1); `/oml/v1/` paths from 1.0, with `/v1/` unchanged; `versions` in host information lists one entry per major version; the manifest's `oml` is the oldest version it needs (03 §3.1). Host information gains `features` per capability type (04 §4.3). Apps ignore response fields they don't know and handle an unknown error type by its HTTP status (04 §4.1). Vendor extensions are named `x-<vendor>-<name>`, with endpoints under `/oml/x/<vendor>/`, and vendors list their names in `EXTENSION-VENDORS.md`; an unknown extension is treated like anything else a host doesn't know (03 §3.2–3.3). A host ignores top-level manifest members it doesn't know, and `x-` members of `app` and of a capability, and an ignored member never grants anything; the manifest schema no longer forbids unknown top-level members. A manifest whose `oml` major version (whole draft number before 1.0) differs from the connection's is `manifest_invalid` (03 §3.1). The host picks the highest ALPN version both sides speak (02 §2.1).
- an optional compatibility profile (09): a plain HTTP listener for existing programs that speak an OpenAI-compatible API (and, optionally, an Ollama-compatible subset), on the same computer and, where the host offers it, the local network, never the internet. Per-program client keys are issued on the host (added there, or paired with a code entered on the host), sent as `Authorization: Bearer`, stored hashed, listed and revocable at once. Client grants follow the rules of app grants. New error type `invalid_key` (04 §4.9), profile `compatibility` (07 §7.1), and `ClientGrant`, `CompatPairRequest`, `CompatPairStarted` and `CompatPairState` in the OpenAPI file. Q2 notes that this answers plain HTTP for existing programs only.
- an optional wake hook (05 §5.5, the accepted answer to Q5): an app asks for it in its manifest (`wake`, 03 §3.7) with the URL of its developer's wake server; the person turns it on at approval (01 §1.4). The app sets a token with `PUT /oml/v0/grant/wake`, and a job asks for a wake-up with `options.wake`. When such a job ends or waits for approval, the host sends the wake server only the token, delayed by up to 5 minutes, joined, at most one a minute, to public `https` addresses only and never after the grant ends. A threat row in 06 §6.2, requirement 9 in 07 §7.2, and `WakeToken`, `WakeUp`, `Grant.wake` and `options.wake` in the OpenAPI file.

Editorial changes before release: the README and overview define OML as a protocol that connects phones and other devices to inference engines over Wi-Fi or the internet; examples use chat and embeddings; open question Q3 is grouped as capability-specific (audio profile), keeping its number.
