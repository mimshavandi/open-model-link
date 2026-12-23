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
- a first conformance test suite (`conformance/`): static manifest and schema checks, and part of the Core and Chat profiles against a host in test mode, over a loopback test binding that is not part of the protocol.

Proposed clarifications before release:

- errors: the `oml` details and `param` listed for each type are required where the host has them, and a request that breaks several rules gets the error of the first failing check, in a fixed order (04 §4.9). The OpenAPI `ErrorBody` requires the same details.

Editorial changes before release: the README and overview define OML as a protocol that connects phones and other devices to inference engines over Wi-Fi or the internet; examples use chat and embeddings; open question Q3 is grouped as capability-specific (audio profile), keeping its number.
