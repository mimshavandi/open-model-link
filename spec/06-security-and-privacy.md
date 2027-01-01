# 6. Security and privacy

> **Status: v0.1 draft.** This file collects the threat model and the rules that follow from it. Rules stated elsewhere still apply; the ones here are restated where they matter for security.

## 6.1 What is protected

- **The user's own data in the host**: chats, memory, files, settings, tool connections, provider keys and other secrets. A paired app has no path to any of it ([01-pairing.md §1.5](01-pairing.md#15-the-grant)).
- **What an app sends and receives**: prompts, audio, voices, results. Only the app and the host can read it.
- **The host's machine**: its compute, memory, disk and battery, which apps share under limits the user sets.
- **The user's control**: nothing is approved, widened or downloaded without the user acting on the host.

## 6.2 Who might attack

| Attacker | Can | Rules that limit it |
|---|---|---|
| Someone on the same network (café, shared flat, compromised router) | See and alter packets; answer or send discovery; send pairing requests | QUIC with TLS 1.3 authenticated by endpoint keys; the host key is pinned from the offer; mDNS answers are only hints, since the key is checked on connect; pairing attempts are rate-limited and failed proofs don't invalidate the offer (§6.3) |
| A relay operator | See endpoint ids, addresses, timing and volume; drop traffic | End-to-end encryption between endpoint keys; relays only where the user chose them, disclosed ([02-transport.md §2.4–2.5](02-transport.md#24-relays-optional)) |
| Someone who sees the pairing QR code or offer text | Try to pair first | One-time 128-bit secret, 10-minute expiry, single use, a check phrase they can't choose, approval on the host (§6.3) |
| A malicious app on the same device as the chosen app | Catch an offer passed through the operating system; reach a loopback port | Offers are never handed to the OS link handler; loopback proxy token and origin checks ([02-transport.md §2.7](02-transport.md#27-using-existing-http-clients)) |
| **Someone who sends the user an offer for their own host** | Get the app to send prompts and voice samples to the attacker's host | The app confirms the host before connecting and warns about offers that weren't scanned (§6.3) |
| A malicious or compromised app, paired | Send any request its key can sign | The manifest bounds the grant on every request; per-app limits; no access to other apps' work or to the user's data; user can revoke |
| A thief with the user's unlocked phone | Use the paired app | Revoke the grant on the host; app keys stored device-only |
| Prompt injection in content an app sends | Steer a model's output | The host runs no tools for an app and has none of the user's data in an app's context (§6.5) |
| Another paired app | Learn about other apps or the host's user from timing or shared caches | Per-grant caches; coarse queue values allowed (§6.7) |
| A paired app with the wake hook | Use the host to make requests to a URL it chose, such as a device on the person's network; learn when the host is busy | `https` only, no redirects, public addresses only, checked when connecting; a fixed body with no job details; delayed, joined and at most one a minute; off unless the person turns it on ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)) |

## 6.3 Pairing

- **The host's key is pinned from the offer.** The app connects to the endpoint id in the offer, and the transport refuses a peer that can't prove that key. An attacker on the network can't stand in for the host.
- **The secret proves the app saw the offer,** and the proof binds the secret to both endpoint keys and to the manifest. A captured proof can't be reused for another key or another manifest.
- **Single use and a short life.** One accepted proof uses the offer up, and it expires within 10 minutes. Failed proofs don't invalidate the offer, so a stranger can't cancel the user's pairing by sending bad proofs; they are rate-limited instead, and a 128-bit secret can't be guessed in the time.
- **The check phrase protects against a leaked offer.** It depends on a nonce the host picks only after the app's key is fixed by the handshake, so no one can choose a key to produce a given phrase. If someone else uses the offer first, the user's app gets `offer_used`. The host then shows a pairing request whose phrase matches nothing on the user's app, and the user refuses it.
- **The check phrase does not protect against a malicious app that the user's own action hands the offer to.** That app is the one pairing, so its phrase matches. Hence offers are scanned or pasted into the app the user chose, and never passed through the operating system's link handling ([01-pairing.md §1.2](01-pairing.md#12-the-pairing-offer)). What remains is that an app's name and developer are declared, not verified, and the host labels them so ([01-pairing.md §1.4](01-pairing.md#14-the-approval-screen)). Verifying who made an app is open ([08-open-questions.md, Q6](08-open-questions.md#q6-verifying-who-made-an-app)).
- **Malicious host offers.** An offer is also a way to send an app to the wrong host. The app shows the host's name as unverified and asks the user to confirm before connecting, warns when the offer wasn't scanned from a screen, and opens a `host_link` only when the user acts.
- **The offer is a secret.** Hosts SHOULD show it only while the user is pairing, and MUST NOT log it.

## 6.4 Grants

- A grant is checked on **every** request: the capability, the bound model, the limits, and that the grant is live.
- Revocation takes effect at once and deletes what the app left on the host ([01-pairing.md §1.6](01-pairing.md#16-revoking-and-ending-a-grant)).
- An app's grant has no bearer token. (A client grant in the optional compatibility profile does, with its own rules: [09-compatibility-profile.md §9.3](09-compatibility-profile.md#93-client-keys), [§9.8](09-compatibility-profile.md#98-security-notes).) It is tied to the app's endpoint key, which is stored device-only and kept out of backups ([01-pairing.md §1.1](01-pairing.md#11-keys)). Someone who extracts that key from a device can act as that app until the user revokes the grant.
- Manifest widening needs consent, is limited to one pending request, and has a cooldown after a refusal ([03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant)).
- A host SHOULD show, per app, its activity: when it last connected, how many requests and jobs it ran, and on which models. It SHOULD NOT show request content in that activity by default.

## 6.5 What the host does with an app's content

- A host MUST process an app's requests only to answer them, and MUST NOT add them to the user's own chats, memory, knowledge or history.
- A host MUST NOT keep request content after answering, except job inputs and results until the job's retention ends ([05-jobs-and-queue.md §5.2.4](05-jobs-and-queue.md#524-results-and-retention)), cloned voices until deleted, and caches kept per grant (§6.7).
- A host MUST NOT use an app's content to train or tune models unless the user chose that for that app, in a setting that says so plainly.
- A host MUST NOT give a model running for an app any tools, files or connections of the host's user. Tool calls in chat ([04-api.md §4.5](04-api.md#45-chat-openai-compatible-subset)) are returned to the app, which runs its own tools.
- A host MUST NOT fetch internet content on an app's behalf (for example remote image URLs).
- A host MUST NOT send an app's content to a model that runs elsewhere unless the grant allows it (`allow_remote`) and the user approved that model.
- Logs SHOULD hold metadata only (times, sizes, model, outcome), never prompts, audio or results.

## 6.6 Voice

Voices are biometric-like data. In v0.1:

- reference audio and cloned voices belong to one grant, are never shared with other apps, and are deleted with the grant or with the capability ([04-api.md §4.7](04-api.md#47-audio));
- a host MAY require consent evidence before making a voice;
- whether consent evidence or audio watermarking is **required by this specification** is open ([08-open-questions.md, Q3](08-open-questions.md#q3-audio-profile-consent-rules-for-voice-cloning)).

## 6.7 Resources and side channels

- Per-app limits ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits)) bound what one app can take.
- A host SHOULD bound memory per request, refuse requests over its size limit with `payload_too_large`, and time out work that makes no progress.
- Long jobs SHOULD pause on battery unless the user allowed otherwise for that app.
- **Caches are per grant.** Prompt, prefix or result caches MUST NOT be shared between grants, or with the host's own user, because response timing would reveal another party's prompts.
- **Queue values reveal activity.** Positions, wait estimates, `host_state`, `loaded` and available memory tell an app when the host's user is busy. A host MAY round them.

## 6.8 Network exposure and tracking

- Hosts accept OML requests only from endpoint ids with a live grant, or for pairing while an offer or pending request is live ([02-transport.md §2.6](02-transport.md#26-requests-on-the-connection)). The optional compatibility profile's listener follows the same idea: pairing with a code only while the user's pairing screen is open, and every other request with a client key ([09-compatibility-profile.md §9.2–9.4](09-compatibility-profile.md#92-where-the-listener-runs)).
- Neither role uses relays, outside address lookup or router port mapping unless the user chose them ([02-transport.md §2.5](02-transport.md#25-rules-on-outside-services-for-both-roles)).
- No 0-RTT application data ([02-transport.md §2.1](02-transport.md#21-iroh-over-quic)).
- **Tracking.** An endpoint id is a stable identifier. Apps SHOULD use a fresh key per host, so that hosts and relays can't link one install across hosts. A host's announcements carry its id on every network it joins; a host MAY leave announcements off on networks the user hasn't chosen ([02-transport.md §2.3](02-transport.md#23-finding-the-host)), and SHOULD let the user turn them off.
- **Wake-ups.** A host with the wake hook on for a grant makes requests to the app's wake server, which learns the host's public address and roughly when the app's work changed state ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)).
- **Names.** The host's display name goes into offers and `GET /oml/v0/host`; hosts SHOULD let the user choose it rather than use the computer's name.

## 6.9 Reporting a vulnerability

See [SECURITY.md](../SECURITY.md).
