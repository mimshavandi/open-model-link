# 9. Compatibility profile

> **Status: v0.1 draft.** This profile is OPTIONAL. Nothing in the other files depends on it, and a host that does not implement it is unaffected.

Many existing programs already speak an OpenAI-compatible HTTP API, and some speak Ollama's: editors, scripts, notebooks, home automation hubs and other apps. They can't pair over the OML transport ([02-transport.md](02-transport.md)), and most can't be changed. The compatibility profile lets a host serve them anyway, under the same consent rules as a paired app: the user approves each program, chooses what it may use, and can take that back at any time.

The profile adds three things:

- a **plain HTTP listener** for a subset of the API ([§9.6](#96-endpoints)), on the same computer and, where the host offers it, on the local network;
- **client keys**: per-program secrets that the host issues through a pairing step on its own screen, sends as `Authorization: Bearer`, and lets the user list and revoke;
- an OPTIONAL **Ollama-compatible subset** for programs that speak only that.

A program that uses this profile is called a **client** in this file. Its key selects its **client grant**, which works like an app's grant ([01-pairing.md §1.5](01-pairing.md#15-the-grant)).

## 9.1 Scope

In scope:

- where the listener may run, and what it must refuse ([§9.2](#92-where-the-listener-runs));
- client keys: how they are made, sent, checked, listed and revoked ([§9.3](#93-client-keys)–[§9.5](#95-the-client-grant));
- which endpoints a client may use, and how OML capabilities map to them ([§9.6](#96-endpoints));
- what changes for errors ([§9.7](#97-errors));
- conformance ([§9.9](#99-conformance)).

Out of scope:

- **Remote access.** Reaching the host from outside the local network is not part of this profile. A host MAY offer it by its own means, for example through a relay with its own device checks. Those means are each implementation's business, and this profile sets no rules for them except that the listener itself is never exposed to the internet ([§9.2](#92-where-the-listener-runs)).
- **Jobs, voices and manifest widening.** `/oml/v0/jobs`, `/oml/v0/voices` and `/oml/v0/grant/manifest` are not served to clients ([§9.6](#96-endpoints)).
- **Limits and policy.** How many clients, which scopes and which capabilities a host offers are each host's choice. This profile defines the handshake, the key lifecycle and revocation, not how much a host allows.

## 9.2 Where the listener runs

The profile defines two **scopes**:

| Scope | Listens on | Who can reach it |
|---|---|---|
| `loopback` | `127.0.0.1` or `::1` only | Programs on the same computer, including other users' programs. |
| `local-network` | Addresses of the network interfaces the user chose | Devices on that network. |

A host MAY offer `loopback` only, both scopes, or neither. Which scopes a host offers is the host's choice; a client finds out from the base URL the host shows it.

A host that implements the profile:

- MUST have the listener off until the user turns it on, and MUST let the user turn it off again. Turning it off stops serving clients at once ([00-overview.md §0.6](00-overview.md#06-requirement-words)); it does not delete client keys;
- MUST NOT listen on an address that is reachable from the internet, MUST NOT ask the router to open a port for the listener (UPnP, NAT-PMP or PCP), and MUST NOT make the listener reachable through a relay ([02-transport.md §2.5](02-transport.md#25-rules-on-outside-services-for-both-roles));
- in the `local-network` scope, MUST listen only on the network interfaces the user picked, never on the wildcard address, and only on interfaces with a private ([RFC 1918](https://www.rfc-editor.org/rfc/rfc1918)), unique local ([RFC 4193](https://www.rfc-editor.org/rfc/rfc4193)) or link-local address. VPN and overlay interfaces (for example a corporate VPN or a mesh network that reaches other places) count as remote, and a host MUST NOT offer them unless the user picks them knowing that;
- in the `local-network` scope, MUST refuse a connection whose source address is not on the subnet of the interface it arrived on;
- MUST refuse a request whose `Host` header is not a loopback address, one of the host's own addresses in an enabled scope, or a host name the user set for the listener, so that a web page can't reach it by DNS rebinding;
- MUST refuse a request that carries an `Origin` header, unless the user allowed that origin for the client key it presents. It MUST NOT answer CORS preflight requests for any other origin. Browsers are not clients by default;
- SHOULD listen on a port it chose at random once and then keeps, and SHOULD NOT listen on another program's well-known port (for example Ollama's) unless the user chose it ([§9.8](#98-security-notes));
- MUST show the user, where the setting is, the base URLs clients use, for example `http://127.0.0.1:52817/v1` and `http://192.168.1.20:52817/v1`.

**Encryption on the local network.** In the `local-network` scope a client key and everything the client sends travel over the network. A host:

- SHOULD offer HTTPS on that scope, with a certificate whose SHA-256 fingerprint it shows next to the base URL, for clients that can pin it;
- MAY offer plain HTTP on that scope, for clients that can't use a self-signed certificate. If it does, it MUST say plainly, when the user turns that on, that anyone on the network can read the requests and copy client keys;
- uses plain HTTP on `loopback`, where nothing leaves the computer.

How a client should authenticate over HTTPS on the local network in a lasting way is open ([08-open-questions.md, Q2](08-open-questions.md#q2-plain-https-on-the-local-network)). This section is the v0.1 placeholder for the compatibility case.

## 9.3 Client keys

A client key is a bearer secret: whoever holds it can act as that client until the user revokes it. That is the cost of serving programs that can't run the OML transport, and it is why every client key is shown, limited, listed and revocable.

**Format.** `omlk_` followed by 43 base64url characters (no padding) that encode 32 bytes from a cryptographically secure random generator. The fixed prefix lets secret scanners recognise a leaked key.

**Sending.** A client sends its key on every request as `Authorization: Bearer <key>`. The host MUST NOT accept a key in a URL, a query parameter or a cookie.

**Checking.** The host:

- MUST store only a hash of each key (for example SHA-256), never the key itself, and MUST compare in constant time;
- MUST show a new key exactly once, when it is issued, and offer to copy it; it can't show it again;
- MUST NOT log keys, or put them in error messages;
- MUST rate-limit failed key checks per source address, counting and slowing only failed attempts: a request with a valid key is never refused because other requests from the same address failed (on `loopback`, every program shares one address);
- MUST refuse a key on a scope other than its client grant's, with `invalid_key`. A key added on the host gets the scope the user chose; a key paired with a code gets the scope the pairing request arrived on.

A client key is not an endpoint key and carries no identity beyond the client grant it selects. Apps that can pair over the OML transport SHOULD do so instead ([01-pairing.md](01-pairing.md)); their keys can't be copied off the device ([06-security-and-privacy.md §6.4](06-security-and-privacy.md#64-grants)).

## 9.4 Pairing a client

There are two ways to issue a client key. A host that implements the profile MUST offer the first, and MAY offer the second.

### 9.4.1 Adding a client on the host

For programs that can't be changed. The user, on the host:

1. chooses "add a program" (the wording is the host's), and gives it a name;
2. chooses its capabilities, the models bound to each, its limits ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits)), its scope where the host offers more than one, and an optional expiry;
3. receives the key once ([§9.3](#93-client-keys)) with the base URL, and pastes both into the program's settings.

The host SHOULD offer only `chat` by default. It MUST show only models that can serve each chosen capability, as at app pairing ([01-pairing.md §1.4](01-pairing.md#14-the-approval-screen)).

### 9.4.2 Pairing with a code

For clients written or updated to use it, such as a home automation hub with a screen. It follows the shape of the OAuth device authorization grant ([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628)), with the host as the only party.

- **Only while the user is pairing.** The host serves `POST /oml/v0/compat/pair` only while the user has its "pair with a code" screen open (the wording is the host's), and answers `unknown_endpoint` at other times. Polls for pairings already started keep working until they end.
- **Only over HTTPS on the network.** In the `local-network` scope, pairing with a code is served only over HTTPS. Over plain HTTP, only adding a client on the host ([§9.4.1](#941-adding-a-client-on-the-host)) is available, since anyone on the network could read the key as it is returned.

1. **The client asks to pair:** `POST /oml/v0/compat/pair` with no key, on an enabled scope, and a JSON body:

   ```json
   { "name": "Kitchen display", "capabilities": ["chat"] }
   ```

   `name` is at most 64 characters, shown as declared by the client and not verified. `capabilities` lists capability types ([03-manifest.md §3.2](03-manifest.md#32-capability-types)) it would like; the user can approve fewer.

2. **The host answers** `202 Accepted`:

   ```json
   { "pairing_id": "Jm4XzQ2v9KpL0aTqR7sW1g", "user_code": "WDJB-MJHT", "expires_in": 600, "interval": 5 }
   ```

   `pairing_id` is a secret, like RFC 8628's device code: at least 128 bits from a cryptographically secure random generator, encoded base64url without padding. Whoever holds it can collect the key, so the client keeps it to itself and the host never shows or logs it.

   `user_code` is 8 characters from the alphabet `BCDFGHJKLMNPQRSTVWXZ` (consonants only, so no look-alike characters and no words), written as two groups of four with a hyphen. The host accepts it typed in either case, with or without the hyphen. It MUST be chosen by a cryptographically secure random generator and MUST expire within 10 minutes.

3. **The client shows the code,** as text and optionally as a QR code that holds only the code. It tells the person to enter it on the host. Over HTTPS, a client that can SHOULD also show a **check number**, computed from the certificate it received:

   ```
   check = uint32_be(first 4 bytes of SHA-256("oml-compat-check-v0" || cert_sha256 || user_code)) mod 1_000_000
   ```

   where `cert_sha256` is the 32-byte SHA-256 of the host's certificate (DER) and `user_code` is the code's 8 ASCII letters without the hyphen. It is written as 6 digits in two groups of three, as in [01-pairing.md §1.3](01-pairing.md#13-the-pairing-exchange).

4. **The user enters the code on the host.** The host MUST require the code to be typed or scanned; choosing a request from a list is not enough, so that a burst of requests from a stranger can't be approved by mistake. The host then shows the client's declared name (labelled unverified, with control and bidirectional-override characters removed, as in [01-pairing.md §1.4](01-pairing.md#14-the-approval-screen)), its source address, the check number computed from its own certificate (over HTTPS), and what it asked for. It tells the user to refuse if the device shows a different check number, since that means someone else's connection sits between them, and the user chooses capabilities, models, limits and scope as in [§9.4.1](#941-adding-a-client-on-the-host), and approves or refuses.

5. **The client polls** `GET /oml/v0/compat/pair/{pairing_id}` no more often than `interval` seconds. The host answers:

   | State | Body |
   |---|---|
   | waiting | `{"state": "pending"}` |
   | approved | `{"state": "approved", "key": "omlk_…", "expires_at": null}` |
   | refused | `{"state": "refused"}` |
   | expired | `{"state": "expired"}` |

   The host returns the key **once**: after the first `approved` answer, the pairing is used up and further polls answer `expired`. A client that loses that answer pairs again. A key that was approved but never collected is dropped when the pairing expires, and never works. The host MAY answer polls only from the source address that started the pairing.

The client MAY abandon a pairing with `DELETE /oml/v0/compat/pair/{pairing_id}`. The host MUST rate-limit pairing requests, and polls and deletes for unknown `pairing_id`s, per source address, MUST hold at most a small number of pending pairings at once (its choice), and MUST NOT log user codes.

## 9.5 The client grant

A client key selects one client grant. It holds what the user chose: name, scope, capabilities with their bound models, limits, `created_at` and `expires_at`. A host SHOULD also show when each client last made a request ([06-security-and-privacy.md §6.4](06-security-and-privacy.md#64-grants)).

With a client key, `GET /oml/v0/grant` returns a `ClientGrant` ([schemas/openapi.yaml](../schemas/openapi.yaml)):

```json
{
  "grant_id": "c_4f1e",
  "client": { "name": "Kitchen display", "scope": "local-network" },
  "capabilities": [ { "id": "chat", "type": "chat", "models": ["example-chat-8b"] } ],
  "limits": { "requests_per_minute": 30, "max_concurrent_requests": 1 },
  "created_at": "2026-12-28T18:00:00Z",
  "expires_at": null
}
```

It has no `app_id`, `host_id`, `manifest_digest` or `pending_manifest`, and its `limits` are only the request limits of [05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits), since clients have no jobs. The client has no manifest: what the user chose on the host bounds the grant, and it can't be widened from the client.

**Everything that holds for an app's grant holds for a client grant,** reading "app" as "client":

- it never gives the user's own data, other apps' or clients' work, or any model or capability outside what the user chose ([01-pairing.md §1.5](01-pairing.md#15-the-grant));
- the host's rules for an app's content apply: no tools, no internet fetches, no content kept after answering, caches per grant, no training without the user's choice ([06-security-and-privacy.md §6.5](06-security-and-privacy.md#65-what-the-host-does-with-an-apps-content), [§6.7](06-security-and-privacy.md#67-resources-and-side-channels));
- every request passes through the host's queue and the client's limits ([05-jobs-and-queue.md](05-jobs-and-queue.md)).

**Revoking.** The user can revoke a client key at any time, and a key with an `expires_at` ends at that time. The client can end its own key with `DELETE /oml/v0/grant`. The host then, at once, does what [01-pairing.md §1.6](01-pairing.md#16-revoking-and-ending-a-grant) requires for an app: refuses new requests with `grant_revoked`, answers waiting and unstarted requests with `grant_revoked`, ends open responses, and deletes what it held for the client. It keeps the hash of the ended key (nothing else) for the same period, at least 24 hours and at most 30 days, so the client can learn why it was refused. After that the key is unknown (`invalid_key`).

**Keyless loopback.** A host MAY serve requests without a key on the `loopback` scope, so that programs on the same computer work without pairing. Whether it does so by default is the host's choice. If it does:

- it MUST show, where the setting is, that it is on, that every program on this computer, including other users' programs, can use what it allows, and let the user turn it off;
- keyless requests share one client grant, which the user configures like any other. The host MUST NOT share prompt, prefix or result caches between keyless requests (each is treated as its own grant for [06-security-and-privacy.md §6.7](06-security-and-privacy.md#67-resources-and-side-channels)), and a keyless request MUST NOT end the grant: `DELETE /oml/v0/grant` without a key is `outside_grant`;
- a request that carries a key is checked as usual, never served as keyless;
- it MUST NOT apply to the `local-network` scope.

## 9.6 Endpoints

A client reaches these endpoints over the listener. Each one behaves as [04-api.md](04-api.md) describes for an app, checked against the client grant; the capability column gives what the grant must include.

### 9.6.1 OpenAI-compatible and OML endpoints

| Method and path | Capability | As in |
|---|---|---|
| `GET /v1/models` | any | [04-api.md §4.2](04-api.md#42-models-and-capabilities) |
| `POST /v1/chat/completions` | `chat`, `vision` | [§4.5](04-api.md#45-chat-openai-compatible-subset) |
| `POST /v1/embeddings` | `embeddings` | [§4.6](04-api.md#46-embeddings) |
| `POST /v1/audio/transcriptions` | `speech-to-text` | [§4.7](04-api.md#47-audio) |
| `POST /v1/audio/speech` | `text-to-speech` (not cloned voices) | [§4.7](04-api.md#47-audio) |
| `POST /v1/images/generations` · `POST /v1/images/edits` | `image` | [§4.8](04-api.md#48-images) |
| `GET /oml/v0/capabilities` · `GET /oml/v0/queue` | any | [§4.2](04-api.md#42-models-and-capabilities), [05 §5.3](05-jobs-and-queue.md#53-queue-feedback) |
| `GET /oml/v0/grant` · `DELETE /oml/v0/grant` | any | [§9.5](#95-the-client-grant) |
| `GET /oml/v0/host` | any | [§4.3](04-api.md#43-host-information) |
| `POST /oml/v0/compat/pair` · `GET`/`DELETE /oml/v0/compat/pair/{pairing_id}` | – (no key) | [§9.4.2](#942-pairing-with-a-code) |

A host serves only the endpoints of the profiles it implements ([07-conformance.md §7.1](07-conformance.md#71-profiles)); the rest are `unknown_endpoint`. These are never served over the listener, and answer `unknown_endpoint`: `/oml/v0/pair` and its sub-paths, `/oml/v0/grant/manifest`, `/oml/v0/voices`, and `/oml/v0/jobs`. A `voice` that names a cloned voice is `outside_grant`.

The request rules of [04-api.md §4.1](04-api.md#41-shape) apply unchanged. In particular, a field the host doesn't support is `unsupported_parameter`, not silently ignored, and model addressing by capability id works as in §4.2. Capability ids for a client grant are its capability types (`chat`, `embeddings` and so on), since the client has no manifest.

### 9.6.2 Ollama-compatible subset (OPTIONAL)

A host MAY also serve this subset of Ollama's HTTP API, for programs that speak only that. It follows Ollama's request and response shapes, with these rules:

| Method and path | Capability | Notes |
|---|---|---|
| `GET /api/version` | any | `{"version": …}` with the host's own implementation version. |
| `GET /api/tags` | any | The models bound to this grant, in Ollama's list shape. |
| `POST /api/chat` | `chat`, `vision` | `messages` with roles `system`, `user`, `assistant`, `tool`; `images` as base64; `tools`, `format` and `options` mapped to the fields of [04-api.md §4.5](04-api.md#45-chat-openai-compatible-subset) under the same grant constraints. |
| `POST /api/generate` | `chat` | `prompt` and `system` are sent as one user and one system message. `raw`, `template`, `context` and `suffix` are `unsupported_parameter`. |
| `POST /api/embed` | `embeddings` | `input` as a string or an array of strings. |

- **Streaming.** Ollama streams by default, as newline-delimited JSON (`application/x-ndjson`), one object per line, the last with `"done": true`. The host follows that, and honours `"stream": false`.
- **Options.** `options.temperature`, `top_p`, `seed`, `stop` and `num_predict` map to `temperature`, `top_p`, `seed`, `stop` and `max_completion_tokens`. Any other option, and `keep_alive`, is `unsupported_parameter` unless the host supports it.
- **Only these paths.** Every path not in this table, for example `/api/show`, answers `unknown_endpoint`.
- **Model management is never served.** `/api/pull`, `/api/push`, `/api/create`, `/api/copy`, `/api/delete`, `/api/blobs` and `/api/ps` answer `unknown_endpoint`. A host never downloads, creates or deletes a model because a client asked ([03-manifest.md §3.6](03-manifest.md#36-a-missing-capability)).
- **Errors** use Ollama's shape, `{"error": "<message>"}`, with the HTTP status of [04-api.md §4.9](04-api.md#49-errors), and add the OML type and details under `oml`: `{"error": "…", "oml": {"type": "outside_grant", …}}`.
- The host MAY listen on Ollama's usual port when the user chooses it ([§9.2](#92-where-the-listener-runs)), and MUST NOT claim to be Ollama: `/api/version` gives its own version, and its name is in `GET /oml/v0/host`.

## 9.7 Errors

Errors on the OpenAI-compatible and OML endpoints use the shape and types of [04-api.md §4.9](04-api.md#49-errors). The profile adds one type:

| `type` | HTTP | Meaning |
|---|---|---|
| `invalid_key` | 401 | No key, a key in the wrong form, a key the host doesn't know, or a key bound to another scope. |

Key checks come before everything else: first `invalid_key`, then `grant_revoked` for a key the host still remembers as ended ([§9.5](#95-the-client-grant)), then the order of checks in §4.9. A `401` answer carries `WWW-Authenticate: Bearer`. A request the listener refuses for its `Host` or `Origin` header, or for its source address ([§9.2](#92-where-the-listener-runs)), gets `403` with no body, or no answer at all.

`POST /oml/v0/compat/pair` and its sub-paths need no key. Their errors are `invalid_request`, `rate_limited`, and `unknown_endpoint` for an unknown `pairing_id` or for `POST` while the user's pairing screen is closed.

## 9.8 Security notes

This profile adds these rows to the threat model ([06-security-and-privacy.md §6.2](06-security-and-privacy.md#62-who-might-attack)):

| Attacker | Can | Rules that limit it |
|---|---|---|
| Anyone who copies a client key (from a config file, a screen, or plain HTTP on the network) | Act as that client until the key is revoked | Keys are shown once, stored hashed, never logged; each key is limited to what the user chose; listed with last use; revocable at once; HTTPS offered on the network; scope binding (§9.2–9.5) |
| A web page in the user's browser | Send requests to the listener from inside the network | `Host` checks against DNS rebinding; requests with `Origin` refused unless allowed for that key (§9.2) |
| Someone on the network flooding pairing requests | Fill the host's list, get a request approved by mistake | Pairing served only while the user's pairing screen is open; codes typed on the host, never chosen from a list; pending pairings capped; rate limits (§9.4.2) |
| Someone on the network polling for keys | Collect a key the user approved for another device | `pairing_id` is a 128-bit secret; polls for unknown ids rate-limited; an uncollected key is dropped at expiry (§9.4.2) |
| Someone in the middle of the network path during pairing | Relay the request and code, and receive the key | Pairing with a code only over HTTPS on the network; a check number from the host's certificate shown on both sides; the source address shown (§9.4.2) |
| Another user's program on the same computer, after the host stops | Bind the freed port and collect the keys and prompts clients send | A port chosen at random rather than a well-known one; keys revocable; this risk is why the host shows when each key was last used (§9.2, §9.5) |
| Another program on the same computer | Use the loopback listener | A key on every request unless keyless loopback is on, which the host shows, with who can then use it; keyless requests share no caches and can't end the grant (§9.5) |
| Anyone on the internet | Reach the listener | Never on an internet-reachable address, no port mapping, no relay; source addresses outside local ranges refused (§9.2) |

## 9.9 Conformance

A host that implements this profile lists `compatibility` in `GET /oml/v0/host` ([07-conformance.md §7.1](07-conformance.md#71-profiles)). It MUST implement [§9.2](#92-where-the-listener-runs)–[§9.7](#97-errors), the `loopback` scope, adding a client on the host ([§9.4.1](#941-adding-a-client-on-the-host)), and the endpoints of §9.6.1 for each capability profile it implements. The `local-network` scope, pairing with a code and the Ollama-compatible subset are OPTIONAL; if a host offers one, it follows its section.

Test checklist (not yet in the conformance suite):

1. With the listener off, nothing answers on the base URL.
2. No key, a malformed key, an unknown key: `401` `invalid_key` with `WWW-Authenticate: Bearer`. A key in a query parameter is refused.
3. A key for one client sees only its own models in `/v1/models` and `/api/tags`.
4. A capability or model outside the client grant: `outside_grant`. An unsupported field: `unsupported_parameter`.
5. After the user revokes a key: `grant_revoked` within 5 seconds for new and waiting requests; after the retention period, `invalid_key`.
6. `DELETE /oml/v0/grant` with a key ends that key.
7. A request with an `Origin` header the key doesn't allow, or a `Host` header that isn't the listener's, is refused.
8. `/oml/v0/pair`, `/oml/v0/jobs`, `/oml/v0/voices`, `/oml/v0/grant/manifest` and Ollama's model management paths answer `unknown_endpoint`.
9. Pairing with a code: `POST /oml/v0/compat/pair` answers `unknown_endpoint` while the pairing screen is closed; an unknown code can't be approved; `pairing_id` has at least 128 bits; the key is returned once; a used or expired pairing answers `expired`; an approved key that was never collected doesn't work after expiry.
12. A key used on the other scope is `invalid_key`. Requests with a valid key keep working while another program's failed attempts are being slowed.
10. Ollama subset: `/api/chat` streams NDJSON ending with `"done": true`, `"stream": false` returns one object, and errors carry `oml.type`.
11. Chat with streaming through `/v1/chat/completions` matches the Chat profile's checks.
