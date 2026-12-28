# 0. Overview and terms

> **Status: v0.1 draft.** Everything here can change before 1.0. No implementation exists yet. Open questions are listed in [08-open-questions.md](08-open-questions.md) and are not decided by any other file.

## 0.1 What Open Model Link is

Open Model Link (OML) is a protocol that **connects phones and other devices to inference engines over Wi-Fi or the internet**. In this specification the inference engine's side is called the **host**. It lets an application on a phone, tablet or computer use AI models that run on a person's own computer. The person pairs the app with the runtime that hosts their models, approves what the app may use, and can take that approval back at any time.

It exists because:

- a phone's memory and power limit the models it can run, while a desktop or home server can run much larger ones, with no per-request cost to anyone;
- a person who already runs models at home should be able to use them from any app they choose, not only from apps made by the vendor of their runtime;
- an app developer should be able to support "use the models on your own computer" once, instead of once per runtime.

OML is general: chat, embeddings, vision, speech, images and long jobs all use the same pairing, grants and transport, and no capability is the main one.

OML is vendor-neutral. Any runtime can implement the host side, and any app can implement the app side.

## 0.2 Roles and parties

The protocol has two roles, app and host. The user is the person both serve.

| Role | What it is | Examples |
|---|---|---|
| **Host** | A runtime on the user's computer that runs models and accepts paired apps. | A desktop AI app or model server, or an adapter in front of one. |
| **App** | An application, on any device, that uses the host's models through a grant. | A chat app on a phone; a writing tool on a laptop. |
| **User** (not a protocol role) | The person who owns the host and approves each app. | |

One host serves many apps. One app may pair with several hosts; each pairing is separate.

The optional compatibility profile adds a third party, the **client**: an existing program that can't pair over the transport and uses a client key instead ([09-compatibility-profile.md](09-compatibility-profile.md)). It is not a protocol role; a host serves it under the same consent rules as an app.

## 0.3 Terms

| Term | Meaning |
|---|---|
| **Endpoint key** | An Ed25519 key pair. Each host and each app install has its own. The public key is the endpoint's identity on the transport ([02-transport.md](02-transport.md)). |
| **Endpoint id** | The 32-byte Ed25519 public key of an endpoint, written as 64 lowercase hexadecimal characters. |
| **Pairing offer** | A one-time code the host shows as a QR code or a link, holding the host's endpoint id, how to reach it, and a one-time secret ([01-pairing.md](01-pairing.md)). |
| **Check phrase** | A short code both sides show during pairing, so the user can confirm they are pairing the app they expect. The compatibility profile uses one too, computed differently ([09-compatibility-profile.md §9.4.2](09-compatibility-profile.md#942-pairing-with-a-code)). |
| **Manifest** | The app's self-declared list of what it needs: capabilities and their constraints ([03-manifest.md](03-manifest.md)). |
| **Capability** | A kind of model function, such as `chat` or `embeddings`, with constraints. |
| **Grant** | The host's record of what the user approved for one app install: which capabilities, bound to which models, with which limits. |
| **Job** | A long-running piece of work, split into segments, with progress, cancel and results ([05-jobs-and-queue.md](05-jobs-and-queue.md)). |
| **Segment** | One independently rendered and saved part of a job. |
| **Client** | In the optional compatibility profile only: an existing program that uses the host's models over a plain HTTP listener with a client key ([09-compatibility-profile.md](09-compatibility-profile.md)). |
| **Client key** | A bearer secret (`omlk_…`) the host issues to one client on its own screen; it selects that client's grant, and the user can revoke it. |
| **Client grant** | The host's record of what the user approved for one client; it works like an app's grant. |
| **Relay** | An optional server that forwards encrypted transport packets when the app and host can't reach each other directly. It never sees content. |

## 0.4 What OML is not

- **Not an account system.** There are no user accounts or passwords. Apps use no bearer tokens; only the optional compatibility profile issues revocable per-program keys, for programs that can't run the transport ([09-compatibility-profile.md](09-compatibility-profile.md)).
- **Not device sync.** A paired app never joins the user's own device group in the host, and never receives the user's chats, memory, files, settings or keys. It receives only answers to its own requests.
- **Not a model store.** A host never downloads a model because an app asked for one ([03-manifest.md §3.6](03-manifest.md#36-a-missing-capability)).
- **Not a business model.** The spec has no pricing or terms of service. Who runs a relay, and on what terms, is each implementation's business.

## 0.5 How the parts fit

```
  App (phone, laptop)                         Host (user's computer)
  ───────────────────                         ──────────────────────
  1. scans QR / pastes offer ── pairing ───▶  shows offer, check phrase,
     sends manifest                           asks the user to approve
                            ◀── grant ──────  capabilities bound to models

  2. API requests           ══ iroh/QUIC ══▶  queue ─▶ models
     (OpenAI-style chat,       direct on the       (per-app limits,
      embeddings, jobs)        same network,        fair turns)
                               or via an
                               optional relay
```

1. **Pairing** ([01](01-pairing.md)) creates the grant.
2. **Transport** ([02](02-transport.md)) carries every request over a mutually authenticated, encrypted QUIC connection, dialled by key.
3. **Manifest** ([03](03-manifest.md)) bounds what the grant can ever cover.
4. **API** ([04](04-api.md)) is HTTP semantics over that connection, with an OpenAI-compatible chat subset.
5. **Jobs and queue** ([05](05-jobs-and-queue.md)) say what an app sees when the host is busy or the work is long.
6. **Security and privacy** ([06](06-security-and-privacy.md)) collects the threat model and the rules that follow from it.
7. **Conformance** ([07](07-conformance.md)) says what an implementation must do to claim support.
8. **The compatibility profile** ([09](09-compatibility-profile.md)), optional, lets existing programs that speak an OpenAI- or Ollama-compatible HTTP API use the host, with a key the user issues and can revoke.

## 0.6 Requirement words

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, NOT RECOMMENDED, MAY and OPTIONAL in this specification are to be interpreted as described in BCP 14 ([RFC 2119](https://www.rfc-editor.org/rfc/rfc2119), [RFC 8174](https://www.rfc-editor.org/rfc/rfc8174)) when, and only when, they appear in all capitals.

**At once.** Where this specification says a host acts "at once", it acts without waiting for queued or running work, or for anything the person on the host does. The protocol sets no number of seconds. [07-conformance.md §7.3](07-conformance.md#73-test-suite) gives the bounds a conformance run uses.

## 0.7 Related work

- **OpenAI-compatible HTTP APIs**, offered by many local runtimes, are the model for the chat subset in [04-api.md](04-api.md). OML adds pairing, per-app grants, discovery with a model's fit, jobs, and capabilities beyond chat.
- **Model Context Protocol** and **Agent2Agent** are open protocols for connecting models to tools and agents to agents. OML is narrower: it connects an app to a person's own models, with that person's consent per app.
- **iroh** ([n0-computer/iroh](https://github.com/n0-computer/iroh), MIT OR Apache-2.0) is the transport ([02-transport.md](02-transport.md)).
