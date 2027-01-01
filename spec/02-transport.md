# 2. Transport

> **Status: v0.1 draft.**

## 2.1 iroh over QUIC

OML runs over **iroh** ([n0-computer/iroh](https://github.com/n0-computer/iroh), licensed MIT OR Apache-2.0): QUIC connections between endpoints that are **dialled by public key**.

- An endpoint's identity is its Ed25519 public key, the endpoint id ([00-overview.md §0.3](00-overview.md#03-terms)).
- The QUIC handshake (TLS 1.3 with raw public keys) authenticates **both** sides by their endpoint keys. There are no certificate authorities and no passwords.
- iroh prefers a direct path, including by hole punching. **If a relay is configured,** an endpoint keeps a connection to it and may send the first packets of a connection through it before a direct path is found, so a configured relay sees metadata even when both sides share a network (§2.4).
- **ALPN carries the version.** Hosts and apps MUST use the ALPN identifier **`oml/0.1`** for this draft. Before 1.0, the ALPN identifier carries the whole draft number (`oml/0.1`, `oml/0.2`), since each draft may break the one before; from 1.0 it carries the major version only (`oml/1`, `oml/2`). An app offers every identifier it speaks, most preferred first; the host picks the highest version both sides speak, and a connection with no identifier in common fails before any request ([04-api.md §4.10](04-api.md#410-versions-features-and-extensions)).
- **No 0-RTT.** Apps MUST NOT send application data in 0-RTT (early data), and hosts MUST NOT act on any request before the handshake has confirmed the peer's endpoint id. Early data can be replayed.
- Implementations MUST use an iroh version, or another implementation of its wire protocol, that does not reveal endpoint ids in cleartext during the handshake, and that interoperates with iroh.

## 2.2 The same-network path MUST work alone

A host and an app on the same local network MUST be able to pair and use every feature of this specification **with no relay, no address lookup service and no other outside server**:

- the host MUST be able to run with relays turned off and with no outside address lookup;
- the pairing offer carries the host's direct local addresses (`a` in [01-pairing.md §1.2](01-pairing.md#12-the-pairing-offer));
- after pairing, the app reaches the host by its last known addresses or by local discovery (§2.3). If the user turned local discovery off and the host's address changes, the app can't find it again on its own; the host MUST say so where the setting is.

## 2.3 Finding the host

An app looks for its host in this order, and uses the first that works:

1. the direct addresses it last used successfully, then those in the original offer;
2. **local discovery** by multicast DNS: hosts MUST support announcing themselves, and MAY leave announcements off on networks the user hasn't chosen. An announcement carries only the endpoint id and addresses, never the host's display name or the user's name. Apps browse only; they MUST NOT announce themselves;
3. the relay the host disclosed, if any (§2.4).

## 2.4 Relays (optional)

A relay forwards encrypted QUIC packets between an app and a host that can't reach each other directly, for example when the phone is away from home.

- **Relays are OPTIONAL.** A conforming host and app need none ([§2.2](#22-the-same-network-path-must-work-alone)).
- **A relay cannot read or change content.** Traffic through it stays end-to-end encrypted and authenticated between the two endpoint keys.
- **A relay does see metadata:** the endpoint ids, both sides' network addresses, when they connect, and how much they send. A host that uses a relay MUST tell the user, before pairing and in its settings, which relay it uses, who runs it, and this list of what it can see.
- **Who runs a relay is the implementation's business.** A host MAY use one it runs, one the user runs, a public one, or none. This specification sets no terms for relays.
- In v0.1 a host that uses a relay gives its URL in the pairing offer (`r`) and in `GET /oml/v0/host`. A standard way for an app to discover a relay away from home is open ([08-open-questions.md, Q1](08-open-questions.md#q1-finding-a-relay-away-from-home)).

## 2.5 Rules on outside services, for both roles

iroh's defaults use public relays, publish endpoint addresses to an outside DNS service, and ask the router to open ports. Implementations MUST turn these off explicitly unless the user chose them:

- A **host** MUST NOT use a relay, publish its endpoint id or addresses to an outside address lookup service (for example a public DNS or DHT publisher), or ask the router to open a port (UPnP, NAT-PMP or PCP), unless the user turned that on. Its settings MUST say what is used and what it reveals.
- An **app** MUST NOT publish its endpoint id or addresses to any outside address lookup service, MUST NOT ask the router to open a port, and MUST NOT use any relay for a host other than the one that host disclosed (a v0.1 placeholder; see [Q1](08-open-questions.md#q1-finding-a-relay-away-from-home)).

## 2.6 Requests on the connection

Each API request uses **its own bidirectional QUIC stream**:

- The app opens a stream and writes one HTTP/1.1 request message ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112)), then the request body.
- The host writes one HTTP/1.1 response message on the same stream, then closes it. A streamed response (server-sent events, [04-api.md §4.4](04-api.md#44-streaming)) uses chunked transfer coding and ends when the stream ends.
- `Host` MUST be the host's endpoint id. Persistent-connection features of HTTP/1.1 (pipelining, keep-alive) are not used: one stream, one exchange.
- Cancelling a request is closing (resetting) its stream. The host MUST then stop the work for that request, unless it is a job ([05-jobs-and-queue.md](05-jobs-and-queue.md)).

The authenticated app endpoint id of the connection is the only credential. After the handshake, the host:

- serves requests from an endpoint id with a live grant;
- serves only `POST /oml/v0/pair` and `/oml/v0/pair/{pending_id}` from other endpoint ids, and only while an offer or a pending request exists for them;
- answers an endpoint id whose grant has ended with `grant_revoked`, then closes the connection, for as long as it keeps that endpoint id ([01-pairing.md §1.6](01-pairing.md#16-revoking-and-ending-a-grant): at least 24 hours, at most 30 days);
- closes any other connection at once, without an answer.

In v0.1 there is no other binding for apps. The optional compatibility profile serves a subset of the API over plain HTTP to existing programs, with client keys ([09-compatibility-profile.md](09-compatibility-profile.md)). Whether a plain HTTPS binding on the local network should also be allowed for apps, for clients that can't run QUIC, is open ([08-open-questions.md, Q2](08-open-questions.md#q2-plain-https-on-the-local-network)).

## 2.7 Using existing HTTP clients

An app library MAY offer a **loopback proxy**: an HTTP server on `127.0.0.1` or `::1` that forwards requests to the host over the OML connection, so code written for OpenAI-compatible APIs can be reused unchanged. If it does, it MUST:

- listen only on a loopback address, on a port chosen at random;
- require a random token of at least 128 bits on every request (for example as the API key that client libraries send in `Authorization: Bearer`), compared in constant time, because other processes on the same device can reach a loopback port;
- refuse requests whose `Host` header is not a loopback address with that port (against DNS rebinding), and refuse requests that carry an `Origin` header (browsers);
- never log the token;
- stop when the app process that started it ends.

The token protects the proxy only; the host still sees only the app's endpoint key.
