# 8. Open questions

> **Status: v0.1 draft.** These are listed, not decided, except where a question's own section gives an accepted answer. Where another file touches one of them, it states the v0.1 behaviour as a placeholder and points here. Each question has its own issue for comments, linked below.

## Protocol-level questions

### Q1. Finding a relay away from home

Discussion: [issue #2](https://github.com/mimshavandi/open-model-link/issues/2).

When the phone leaves the home network, it can reach the host only through a relay (or a path the user opened, such as a VPN). In v0.1 the only mechanism is that the host puts its relay URL in the pairing offer and in `GET /oml/v0/host` ([02-transport.md §2.4](02-transport.md#24-relays-optional)).

Open: should there be a standard way for an app to discover a host's relay, or for a host to change relays later and tell its paired apps? Options include a signed relay update sent over the connection while at home, a published record under the host's key, or leaving it to each implementation.

### Q2. Plain HTTPS on the local network

Discussion: [issue #3](https://github.com/mimshavandi/open-model-link/issues/3).

Some simple clients (scripts, embedded devices, environments without QUIC or UDP) can't use iroh. v0.1 has no other binding ([02-transport.md §2.6](02-transport.md#26-requests-on-the-connection)).

The optional compatibility profile ([09-compatibility-profile.md](09-compatibility-profile.md)) answers this for existing programs only, with revocable bearer keys and HTTPS where the client can pin the host's certificate. It does not settle the question for apps.

Open: should hosts be allowed, or required, to offer the same API over HTTPS on the local network, and if so, how does the client authenticate? Options include mutual TLS with the pairing keys, a pinned self-signed host certificate plus a request signature with the app's key, or a bearer token issued at pairing (simplest for clients, but it can be copied and replayed).

### Q4. Versioning and capability negotiation

Discussion: [issue #5](https://github.com/mimshavandi/open-model-link/issues/5).

v0.1 uses the ALPN identifier `oml/0.1`, a manifest field `"oml": "0.1"`, `/oml/v0/` paths, and a list of draft versions in `GET /oml/v0/host`. These are placeholders.

Open:
- How are versions numbered, and what counts as a breaking change?
- How do an app and a host agree on a version: ALPN, a handshake request, or both?
- How are new capability types and constraints added without breaking older hosts and apps: a registry, namespaced extensions (for example `x-vendor-…`), or revisions of this specification only?
- How does a host say which optional fields of a capability it supports, beyond the profile list?

#### Decision (accepted, 2027-01-01)

> This answer was accepted on 2027-01-01, after comments in issue #5. Its rules are now in [04-api.md §4.10](04-api.md#410-versions-features-and-extensions) and §4.1 and §4.3, [02-transport.md §2.1](02-transport.md#21-iroh-over-quic), [03-manifest.md §3.1–3.3](03-manifest.md#31-what-the-manifest-is), [07-conformance.md §7.1](07-conformance.md#71-profiles) and the schemas; where this section and those chapters differ, the chapters apply. The questions for comment below stay open.

**Summary.** The issue's leaning, made precise: `MAJOR.MINOR` versions; ALPN carries the major version only; host information lists the minor version and, per capability, the optional fields the host supports; vendor extensions use an `x-` prefix and follow the existing "no silent ignoring" rule rather than being ignored.

**1. Numbering.**

- A version is `MAJOR.MINOR`. From 1.0, a minor version only adds; anything that breaks needs a new major version.
- **Breaking:** removing or renaming an endpoint, field, capability type, constraint or error type; changing what a value means; making something optional required; adding a requirement that existing apps or hosts would fail.
- **Not breaking:** adding an optional request field, a response field, an endpoint, a capability type, a constraint, an error type, a profile, or a `paused_reason`. To keep these safe, every app MUST ignore response fields it doesn't know, and MUST handle an error `type` it doesn't know by its HTTP status.
- **Drafts.** Before 1.0, every `0.N` draft may break the one before. That is why drafts are named by their whole number below.

**2. Agreeing on a version.**

- **ALPN carries the major version:** `oml/1`, `oml/2`. Before 1.0 it carries the whole draft number, `oml/0.1`, `oml/0.2`, since each draft may break. An app offers every ALPN it speaks, most preferred first; QUIC picks one, and a connection with no common ALPN fails before any request.
- **Paths follow the major version:** `/oml/v1/…` from 1.0 (`/oml/v0/…` for all drafts). The OpenAI-compatible `/v1/…` paths keep their names: they follow the OpenAI API's shape, not OML's version.
- **Host information gives the minor version:** `GET /oml/v1/host` lists `versions`, for example `["1.3"]`, one entry per major version it speaks. A host that implements `1.3` implements every earlier `1.x`.
- **The manifest gives the oldest minor version it needs:** `"oml": "1.2"`. A host on an older minor version of the same major treats what it doesn't know as below.
- No separate handshake request: ALPN and host information are enough, and add no round trip.

**3. Which optional parts a host supports.**

Host information gains `features`, per capability type, listing the optional constraints and request fields the host supports:

```json
{
  "features": {
    "chat": { "constraints": ["tool_calls", "json_output", "min_context_tokens"], "request_fields": ["seed", "stop", "parallel_tool_calls"] },
    "embeddings": { "constraints": ["min_input_tokens"], "request_fields": ["dimensions"] }
  }
}
```

- An app SHOULD read `features` before sending an optional field, instead of learning from `unsupported_parameter`.
- `unsupported_parameter` stays the answer to a field the host doesn't support ([04-api.md §4.1](04-api.md#41-shape)), so `features` is a convenience, never a reason to ignore a field.
- `features` lists what the host's code supports. What a grant allows is still in `GET /oml/v1/grant` and `GET /oml/v1/capabilities`.

**4. Extensions.**

- **Names.** Vendor extensions are named `x-<vendor>-<name>`: capability types, constraints, request and response fields, and `paused_reason` values. Extension endpoints live under `/oml/x/<vendor>/…`. `<vendor>` is lowercase letters and digits, and a vendor SHOULD add it to a plain list in this repository so that two vendors don't pick the same one. The list is first come, first served, not an approval.
- **No silent ignoring still holds.** An extension a host doesn't know is treated like anything else it doesn't know:
  - in a request: `unsupported_parameter` ([04-api.md §4.1](04-api.md#41-shape));
  - in a manifest, as a capability type: the rule of [03-manifest.md §3.2](03-manifest.md#32-capability-types) (rejected if `required`, otherwise left out and shown on the approval screen);
  - in a manifest, as a constraint: the capability is treated as one the host can't meet, by the same rule, since a constraint narrows what the app needs;
  - in a response: apps ignore it (§1).
- **Promotion.** Once two independent implementations use an extension in the same way, it MAY be added to the specification in a minor version, without the `x-` prefix. For the rest of that major version, a host that supported the `x-` name SHOULD accept both names.

**5. What else changes.** The ALPN text in 02 §2.1; `/oml/v1/` paths at 1.0; the meaning of `"oml"` in the manifest; `versions` and `features` in host information and the schemas; the response and error rules of §1 in 04; a check in the conformance suite that a host's `features` match what it accepts.

**Questions for comment.**

- Should ALPN carry only the major version from 1.0, so that a minor upgrade never changes the connection, or also the minor version, so that a mismatch fails earlier?
- Is a plain vendor list in this repository enough to avoid clashes, or should vendors use a domain name (`x-example.com-…`)?
- Should `features` also list optional response fields, or only what an app can send?

### Q5. Telling an app that a job has finished

Discussion: [issue #6](https://github.com/mimshavandi/open-model-link/issues/6).

A phone app is often not running when a long job finishes. v0.1 has no push: the app polls or listens while connected ([05-jobs-and-queue.md §5.2.4](05-jobs-and-queue.md#524-results-and-retention)).

Open: should OML define a way for a host to wake an app (which on phones means the platform's push services and a sender that holds the app's push credentials), and what may such a wake-up contain?

#### Decision (accepted, 2027-01-01)

> This answer was accepted on 2027-01-01, after comments in issue #6. Its rules are now in [05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional), [03-manifest.md §3.7](03-manifest.md#37-the-wake-hook), [01-pairing.md §1.4](01-pairing.md#14-the-approval-screen), [06-security-and-privacy.md](06-security-and-privacy.md), [07-conformance.md §7.2](07-conformance.md#72-requirements-that-are-easy-to-miss) and the schemas; where this section and those chapters differ, the chapters apply. The questions for comment below stay open.

**Summary.** Option 2, as an optional **wake hook**, with less in the wake-up than the issue's leaning suggests: no job id and no status, only a token that tells the app's developer which device to wake. Option 1 stays valid for every host and app that don't implement it. Option 3 is not taken: OML needs no central service.

**1. Who is involved.** The host never talks to a phone platform's push service. The app's developer runs a small **wake server** that holds the app's push credentials. The host sends it a request; the wake server sends a silent push; the app wakes, connects to the host as usual and reads its jobs.

**2. What a wake-up contains.** Only:

```json
{ "oml_wake": 1, "token": "wk_Qm9vdGgtc3RyZWV0LXRva2VuLWV4YW1wbGU" }
```

- `token` is chosen by the app, at least 128 random bits, unique to this grant. It lets the wake server find the device. It says nothing about the host or the person.
- **No job id, no status, no title, no counts, no content.** The app learns everything from the host once connected (`GET /oml/v0/jobs`). A job id or a status would tell the developer's server nothing it needs and something about the person's use.

**3. Setting it up.**

- The manifest declares the wake hook as a request, with the wake server's URL. The approval screen shows it as its own line, off unless the person turns it on, with plain words: the app's developer will learn when something this app asked for has changed, and this computer's internet address.
- Once granted, the app sets or replaces its token with `PUT /oml/v0/grant/wake` (`{ "token": "…" }`) and removes it with `DELETE`. Changing the URL needs a manifest update the person approves ([03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant)).
- A job asks for a wake-up with `options.wake: true`. Without it, nothing is sent for that job.

**4. When the host sends one.** When a job that asked for it ends (`completed`, `failed` or `cancelled`), or moves to `paused` with `awaiting_approval`. Never while the app is connected and listening to the job's events. A host:

- MAY delay a wake-up by up to 5 minutes and SHOULD join wake-ups for the same grant that fall in that time into one, so that the timing reveals less about when the host is busy;
- MUST send at most one wake-up per grant per minute;
- sends nothing after the grant is revoked or ended, and deletes the token then.

**5. Sending it safely.** The host makes a request to a URL an app supplied, so it is treated like any request to an outside address:

- `https` only, with the certificate checked; no redirects followed;
- the URL's host MUST resolve only to public addresses: never loopback, private, unique local, link-local or the host's own addresses, checked at connect time, so that the hook can't be used to reach devices on the person's network;
- a fixed body (above), a short timeout, at most 3 attempts with backoff, and the response body ignored;
- through the same proxy the host uses for its other outbound requests, if the person set one.

**6. What it costs privacy.** The developer's server learns the host's public address and roughly when work for the app changed state. It never learns what the work was. This is why the hook is optional, off by default, shown on the approval screen, and delayed and joined as above.

**7. What else changes.** A `wake` field in the manifest and the `Grant` schema; `options.wake` in job creation; the `PUT` and `DELETE` on `/oml/v0/grant/wake`; a threat row in [06-security-and-privacy.md](06-security-and-privacy.md) (requests to app-supplied URLs); and conformance checks for the address rules, the body, and silence after revocation (with a test-mode control that captures wake-ups instead of sending them).

**Questions for comment.**

- Is a wake-up with no job id useful enough for apps, or do they need the job id to show a useful notice before connecting?
- Should a host offer to send wake-ups through its relay ([Q1](#q1-finding-a-relay-away-from-home)), so the wake server doesn't learn the host's address?
- Is 5 minutes the right limit for the delay?

### Q6. Verifying who made an app

Discussion: [issue #7](https://github.com/mimshavandi/open-model-link/issues/7).

An app's name and developer are declared in its manifest and labelled as unverified ([06-security-and-privacy.md §6.3](06-security-and-privacy.md#63-pairing)).

Open: is a way to verify them worth its cost, for example a developer key that signs manifests, tied to a domain or an app store listing?

## Capability-specific questions

These concern one capability or profile, not the protocol as a whole. They keep their numbers so existing links stay valid.

### Q3. Audio profile: consent rules for voice cloning

Discussion: [issue #4](https://github.com/mimshavandi/open-model-link/issues/4).

Cloning a voice can harm the person whose voice it is. v0.1 lets a host ask for consent evidence and refuse with `consent_required`, and scopes voices to one grant ([04-api.md §4.7](04-api.md#47-audio), [06-security-and-privacy.md §6.6](06-security-and-privacy.md#66-voice)).

Open: should the specification **require** any of these, or leave them to hosts?
- proof that the reference voice is the user's own (for example reading a random phrase live);
- a statement of consent from the voice's owner;
- audio watermarking of cloned speech, and which scheme;
- a record of which voice made which audio.
