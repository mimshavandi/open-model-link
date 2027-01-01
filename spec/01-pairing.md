# 1. Pairing

> **Status: v0.1 draft.**

Pairing creates a **grant**: the host's record that one app install may use some of the host's models, within limits the user approved. It needs no account and no outside server.

## 1.1 Keys

- Each **host** has one long-term endpoint key (Ed25519). Its public key is the host's endpoint id.
- Each **app install** has its own endpoint key. An app SHOULD create a fresh key for each host it pairs with, so that hosts and relays can't link one install across hosts ([06-security-and-privacy.md §6.8](06-security-and-privacy.md#68-network-exposure-and-tracking)). An app on two devices is two installs with two keys and two grants.
- Private keys MUST NOT leave the device that created them. An app MUST store its keys so that they are not synchronised to other devices and not included in backups (for example, on iOS, a Keychain item with a `…ThisDeviceOnly` accessibility class).
- Per-connection key agreement is part of the transport's TLS 1.3 handshake ([02-transport.md](02-transport.md)); pairing adds no key-agreement key of its own.

## 1.2 The pairing offer

The user starts pairing on the host ("Pair an app"). The host creates a **pairing offer** and shows it as a QR code, and as text the user can copy. The offer is a URI:

```
oml:pair?v=0.1&h=<host endpoint id>&s=<secret>&e=<expiry>&a=<addr>&a=<addr>&r=<relay url>&n=<host name>
```

| Parameter | Required | Meaning |
|---|---|---|
| `v` | yes | The draft version of the offer format: `0.1`. |
| `h` | yes | The host's endpoint id (64 lowercase hex characters). |
| `s` | yes | A one-time secret of 128 bits (16 bytes) from a cryptographically secure random generator, encoded base64url without padding (22 characters). |
| `e` | yes | Expiry as a Unix time in seconds. The host MUST set it no more than 10 minutes after creation. |
| `a` | no, repeatable | A direct address of the host on the local network, `ip:port` (IPv6 in brackets). |
| `r` | no | The URL of the relay the host uses ([02-transport.md §2.4](02-transport.md#24-relays-optional)). |
| `n` | no | The host's display name, percent-encoded; at most 64 characters after decoding. Shown to the user as unverified; never trusted for identity. Hosts SHOULD let the user choose it rather than use the computer's name, which often contains the user's own name. |

Unknown parameters MUST be ignored. An offer with neither `a` nor `r` is valid only where the app can find the host by local discovery ([02-transport.md §2.3](02-transport.md#23-finding-the-host)).

**How the offer reaches the app.**

- The app SHOULD get the offer by scanning the QR code **inside the app the user chose**, or by the user pasting the text into that app.
- A host MUST NOT hand the offer to the operating system's link handling (for example by opening an `oml:` URI), because any app can register for a scheme and catch it ([06-security-and-privacy.md §6.3](06-security-and-privacy.md#63-pairing)).
- Before it connects, the app MUST show the user the host's name (labelled unverified) and ask them to confirm, and MUST warn when the offer came as pasted text or from another app rather than from a scanned code ([06-security-and-privacy.md §6.3](06-security-and-privacy.md#63-pairing), malicious host offers).

**Use of an offer.** The host MUST accept at most one pairing per offer: the first request with a valid proof (§1.3) uses the offer up, whether or not the user then approves. The host MUST invalidate the offer when it expires or when the user cancels it. Failed proofs do not invalidate it; the host rate-limits them instead (§1.3).

## 1.3 The pairing exchange

1. **The app connects** to the host's endpoint id over the transport, using the addresses or relay in the offer. The transport verifies that the peer holds the private key for `h`, so the host's key is pinned from the offer onward. The app's own endpoint id (`app_id`) is authenticated by the same handshake.
2. **The app sends a pairing request,** `POST /oml/v0/pair` ([04-api.md](04-api.md)), with:
   - its manifest ([03-manifest.md](03-manifest.md));
   - a **proof** that it knows the secret:

     ```
     proof = HMAC-SHA-256(key = secret,
                          msg = "oml-pair-v0" || host_id || app_id || SHA-256(JCS(manifest)))
     ```

     where `secret` is the 16 decoded bytes, `host_id` and `app_id` are the raw 32-byte public keys, `JCS` is the JSON Canonicalization Scheme ([RFC 8785](https://www.rfc-editor.org/rfc/rfc8785)) and `||` is concatenation. The manifest MUST be I-JSON ([RFC 7493](https://www.rfc-editor.org/rfc/rfc7493)); the host MUST reject a manifest with duplicate member names. The proof is sent base64url without padding.
3. **The host checks the request** before doing anything else with it:
   - the body is at most 64 KiB (`payload_too_large` otherwise);
   - the proof matches, compared in constant time (`pairing_failed` otherwise);
   - the offer is still unused (`offer_used` otherwise);
   - the manifest is valid ([03-manifest.md §3.1](03-manifest.md#31-what-the-manifest-is); `manifest_invalid` otherwise, which does not use the offer up).

   The host MUST rate-limit pairing attempts per remote endpoint id and, where it sees the peer's own address rather than a relay's, per network address, and SHOULD limit how many unauthenticated pairing requests it handles at once.
4. **The host accepts the proof** and answers `202 Accepted` with a `pending_id` and a fresh random 16-byte **nonce** (`nonce_h`). The offer is now used up.
5. **Both sides show the check phrase:**

   ```
   phrase = uint32_be(first 4 bytes of SHA-256("oml-check-v0" || host_id || app_id || nonce_h)) mod 1_000_000
   ```

   written as 6 decimal digits with leading zeros, shown as two groups of three, for example `482 913`. The app MUST show it only after it has received `nonce_h`, and keeps showing it until the exchange ends. Because `app_id` is fixed by the handshake before the host chooses `nonce_h`, no one can choose a key that produces a phrase they want.
6. **The user approves on the host.** The host shows ([§1.4](#14-the-approval-screen)) the app's declared name, the check phrase, and what the manifest asks for. The user compares the phrase with the one on the app, chooses which models to allow for each capability, sets limits, and approves or refuses.
7. **The app learns the outcome** by polling `GET /oml/v0/pair/{pending_id}` on any connection with the same key. It answers `pending`, `approved` (with the grant, §1.5), `refused` or `expired`. The app may abandon the request with `DELETE /oml/v0/pair/{pending_id}`, and the host then removes it from its approval screen. A pending request expires 5 minutes after the offer's expiry.

Test vectors for the offer, the proof, `manifest_digest` and the check phrase are in [conformance/fixtures/vectors/pairing.json](../conformance/fixtures/vectors/pairing.json).

If the host answers `offer_used` in step 3, another device used the offer first. The app MUST tell the user so, and SHOULD tell them to refuse the pending request on the host.

## 1.4 The approval screen

The host MUST show, before the user approves:

- the app's declared name, developer and purpose, labelled as **declared by the app, not verified**, with control and bidirectional-override characters removed;
- the check phrase;
- each capability in the manifest, with the app's stated purpose, its constraints, and whether the app marked it required;
- for each capability, **only the host's models that meet its constraints** ([03-manifest.md §3.5](03-manifest.md#35-matching-models-to-capabilities)), with their fit on this machine;
- the per-app limits the host will apply ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits)), which the user can change;
- whether any approved model runs somewhere other than this computer ([03-manifest.md §3.3](03-manifest.md#33-constraints));
- if the manifest asks for the wake hook and the host implements it, the hook as its own line, off unless the user turns it on ([03-manifest.md §3.7](03-manifest.md#37-the-wake-hook)).

The user MAY approve only some capabilities. A capability the user refuses is not in the grant. A capability the user approves but for which no model matches is in the grant with no bound model ([03-manifest.md §3.6](03-manifest.md#36-a-missing-capability)).

## 1.5 The grant

A grant is held by the host and identified by the app's endpoint id. It contains:

| Field | Meaning |
|---|---|
| `grant_id` | An opaque id chosen by the host. |
| `app_id` | The app install's endpoint id. |
| `host_id` | The host's endpoint id. |
| `manifest_digest` | `SHA-256(JCS(manifest))` of the manifest the user approved, hex. |
| `capabilities` | For each approved capability: its manifest `id`, `type`, and the model ids the user bound to it (possibly none). |
| `limits` | The per-app limits ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits)). |
| `pending_manifest` | A widened manifest waiting for the user's consent, if any ([03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant)). |
| `created_at`, `expires_at` | Times in RFC 3339. `expires_at` is null unless the user chose an expiry. |

The app reads its grant with `GET /oml/v0/grant`. The schema is in [schemas/openapi.yaml](../schemas/openapi.yaml).

**What a grant never gives:**

- membership of the user's own device group, or any sync of the user's data;
- the user's chats, memory, files, settings, tool connections, provider keys or other secrets;
- another app's requests, voices, jobs or results;
- any model or capability outside the approved manifest ([03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant)).

## 1.6 Revoking and ending a grant

- **The user can revoke a grant at any time** on the host. The host MUST then, at once ([00-overview.md §0.6](00-overview.md#06-requirement-words)):
  - refuse every new request from that app with `grant_revoked`;
  - answer each of the app's requests that is waiting in the queue, or running without having sent its response headers, with `grant_revoked`; a response already being streamed ends when the host closes its stream;
  - close the app's open connections;
  - cancel the app's queued and running work;
  - delete the app's job results, cloned voices, pending consent requests, and anything else it holds for the grant, including per-grant caches.
- **The app can end its own grant** with `DELETE /oml/v0/grant`, with the same effect.
- A grant with an `expires_at` ends at that time, with the same effect.
- **How long `grant_revoked` is answered.** So that an app can learn why it was refused, the host MUST keep the ended grant's `app_id` and end time (nothing else) for at least 24 hours after the grant ends, and answer that app's requests with `grant_revoked` before closing the connection ([02-transport.md §2.6](02-transport.md#26-requests-on-the-connection)). It MAY keep them for up to 30 days, and MUST NOT keep them longer.
- After the host forgets the `app_id`, the app is an unknown endpoint: its connections are closed without an answer (02 §2.6). An app whose connections close at once, without an answer, SHOULD tell its user that it may no longer be paired, rather than retry without end.
- An app whose grant has ended can only pair again with a fresh offer.

## 1.7 Pairing an app on the same computer

An app on the same computer as the host pairs the same way: the user copies the offer text from the host and pastes it into the app they chose, or the app scans the code from the screen. The host does not open the app through a link (§1.2).
