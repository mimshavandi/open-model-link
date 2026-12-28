# 8. Open questions

> **Status: v0.1 draft.** These are listed, not decided. Where another file touches one of them, it states the v0.1 behaviour as a placeholder and points here. Each question has its own issue for comments, linked below.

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

### Q5. Telling an app that a job has finished

Discussion: [issue #6](https://github.com/mimshavandi/open-model-link/issues/6).

A phone app is often not running when a long job finishes. v0.1 has no push: the app polls or listens while connected ([05-jobs-and-queue.md §5.2.4](05-jobs-and-queue.md#524-results-and-retention)).

Open: should OML define a way for a host to wake an app (which on phones means the platform's push services and a sender that holds the app's push credentials), and what may such a wake-up contain?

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
