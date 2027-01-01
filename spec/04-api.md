# 4. API

> **Status: v0.1 draft.** The machine-readable description is [schemas/openapi.yaml](../schemas/openapi.yaml). Where this text and the OpenAPI file disagree, this text wins and the difference is a bug.

## 4.1 Shape

- Requests travel over the transport in [02-transport.md §2.6](02-transport.md#26-requests-on-the-connection): one HTTP/1.1 exchange per QUIC stream. There is no API key; the connection's authenticated app endpoint id selects the grant. The one exception is the optional compatibility profile, whose plain HTTP listener takes a client key as `Authorization: Bearer` ([09-compatibility-profile.md](09-compatibility-profile.md)).
- Bodies are JSON (`application/json`, UTF-8) unless stated. Audio uploads use `multipart/form-data`, like the OpenAI audio API.
- Paths under `/v1/` follow the OpenAI API's shape, so developers can reuse what they know, and keep their names across OML versions. Paths under `/oml/v0/` are OML's own; they follow OML's major version (§4.10).
- **No silent ignoring.** A host MUST answer `unsupported_parameter` for a request field it does not support, rather than ignore it, except fields this document lists as "ignored". An app SHOULD read the host's `features` (§4.3) before sending an optional field, rather than learn from `unsupported_parameter`.
  - This applies at every level of the objects this document defines, for example the items of `messages`, their content parts, `stream_options`, `response_format` and the items of `tools`. `param` gives the field's path, for example `messages[2].audio`.
  - One field is answered otherwise: `options.wake` in a job, when the grant has no wake hook, including on a host that doesn't implement it, is `outside_grant` ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)).
  - It does not apply inside JSON the app passes as data: the JSON Schemas in `tools[].function.parameters` and `response_format.json_schema`, and `metadata`.
  - A field whose value is `null` is treated as absent, so that an app can send back a message as an OpenAI-compatible client keeps it (for example with `"refusal": null`).
- **Apps and what they don't know.** An app MUST ignore response fields it doesn't know, and MUST handle an error `type` it doesn't know by its HTTP status (§4.9). This is what lets a minor version add fields and error types (§4.10).
- Every request is checked against the grant ([03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant)) and passes through the host's queue ([05-jobs-and-queue.md](05-jobs-and-queue.md)).

| Method and path | Capability | Section |
|---|---|---|
| `POST /oml/v0/pair` · `GET /oml/v0/pair/{pending_id}` · `DELETE /oml/v0/pair/{pending_id}` | – (pairing only) | [01-pairing.md §1.3](01-pairing.md#13-the-pairing-exchange) |
| `GET /oml/v0/host` | any | §4.3 |
| `GET /oml/v0/grant` · `DELETE /oml/v0/grant` | any | [01-pairing.md §1.5–1.6](01-pairing.md#15-the-grant) |
| `POST /oml/v0/grant/manifest` | any | [03-manifest.md §3.4](03-manifest.md#34-the-manifest-bounds-the-grant) |
| `PUT /oml/v0/grant/wake` · `DELETE /oml/v0/grant/wake` | any (the wake hook, optional) | [05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional) |
| `GET /oml/v0/capabilities` | any | §4.2 |
| `GET /v1/models` | any | §4.2 |
| `POST /v1/chat/completions` | `chat`, `vision` | §4.5 |
| `POST /v1/embeddings` | `embeddings` | §4.6 |
| `POST /v1/audio/transcriptions` | `speech-to-text` | §4.7 |
| `POST /v1/audio/speech` | `text-to-speech`, `voice-clone` | §4.7 |
| `POST /oml/v0/voices` · `GET /oml/v0/voices` · `DELETE /oml/v0/voices/{voice_id}` | `voice-clone` | §4.7 |
| `POST /v1/images/generations` · `POST /v1/images/edits` | `image` | §4.8 |
| `GET /oml/v0/queue` | any | [05-jobs-and-queue.md §5.3](05-jobs-and-queue.md#53-queue-feedback) |
| `POST /oml/v0/jobs` and `/oml/v0/jobs/...` | `long-render`, `music` | [05-jobs-and-queue.md §5.2](05-jobs-and-queue.md#52-jobs) |
| `POST /oml/v0/compat/pair` · `GET`/`DELETE /oml/v0/compat/pair/{pairing_id}` · `POST /oml/v0/compat/pair/{pairing_id}/reveal` | – (compatibility profile's listener only, no key) | [09-compatibility-profile.md §9.4.2](09-compatibility-profile.md#942-pairing-with-a-code) |

## 4.2 Models and capabilities

`GET /oml/v0/capabilities` returns what this grant can use right now:

```json
{
  "capabilities": [
    {
      "id": "assistant",
      "type": "chat",
      "models": [
        {
          "id": "example-chat-8b",
          "name": "Example Chat 8B",
          "runs_on": "this_computer",
          "loaded": true,
          "fit": { "rating": "good", "memory_required_bytes": 6000000000,
                   "memory_available_bytes": 12000000000,
                   "speed": { "tokens_per_second": 24.0 }, "measured": true },
          "languages": ["en", "de"],
          "context_tokens": 32768
        }
      ],
      "status": "ready"
    },
    { "id": "search", "type": "embeddings", "models": [], "status": "missing",
      "host_link": "examplehost://models/add?capability=embeddings" }
  ]
}
```

- `status` is `ready` (at least one bound model can run), `busy` (can run, but the queue is long), `unavailable` (models are bound but none can run now, for example the computer is short of memory) or `missing` (none bound; see `capability_missing`). A host that can estimate waits reports `busy` when its estimate for new work is long, by its own measure. A host without an estimate reports `busy` while other work is already waiting to run, and `ready` otherwise.
- `host_link` is the host's link for adding a model ([03-manifest.md §3.6](03-manifest.md#36-a-missing-capability)). A host that has no such link leaves the field out, rather than sending `null` or an empty string.
- `fit.rating` says how the model fits this computer now:
  - `good`: it fits in the memory available with room to spare, and runs at a usable speed for its capability;
  - `tight`: it runs, but near the limit. The host expects a shorter usable context, a lower speed, or other models to be unloaded first, and it may fail if memory runs short;
  - `too_large`: the host expects it not to run on this computer;
  - `unknown`: the host can't tell.

  `memory_required_bytes`, `memory_available_bytes` and `speed`, where given, let an app judge for itself; `measured` says whether they come from runs on this computer.
- `runs_on` is `this_computer` or `elsewhere` ([03-manifest.md §3.3](03-manifest.md#33-constraints), `allow_remote`).
- **Model addressing.** Wherever a request takes `model`, the app MAY send either a model id from this list or a capability `id` from its manifest. With a capability id, the host picks one of the models bound to it, and SHOULD prefer one that is already loaded.

`GET /v1/models` returns the same models in the OpenAI list shape (`{"object":"list","data":[{"id":…,"object":"model","created":…,"owned_by":…}]}`), limited to models bound to this grant.

## 4.3 Host information

`GET /oml/v0/host` returns the host's name, implementation name and version, the versions it speaks (`versions`, §4.10), the optional parts of each capability type it supports (`features`), its relay if any (and who runs it), its limits on request size, the result retention for jobs ([05-jobs-and-queue.md §5.2.4](05-jobs-and-queue.md#524-results-and-retention)), and whether it is currently pausing long jobs (for example on battery).

```json
{
  "name": "Studio desktop",
  "implementation": { "name": "example-host", "version": "2.1.0" },
  "versions": ["0.1"],
  "profiles": ["core", "chat"],
  "features": {
    "chat": { "constraints": ["tool_calls", "json_output", "min_context_tokens"], "request_fields": ["seed", "stop", "parallel_tool_calls"] },
    "embeddings": { "constraints": ["min_input_tokens"], "request_fields": ["dimensions"] }
  },
  "relay": null,
  "max_request_bytes": 33554432,
  "job_result_retention_seconds": 86400,
  "long_jobs_paused_reason": null
}
```

- A host SHOULD include `features`. It lists, for each capability type the host serves, the optional constraints ([03-manifest.md §3.3](03-manifest.md#33-constraints)) and the optional request fields it supports. It lists what the host's code supports; what a grant allows is in `GET /oml/v0/grant` and `GET /oml/v0/capabilities`.
- A host MUST list in `features` only what it accepts, and MUST accept what it lists there, where the grant allows it.
- An app MUST ignore a capability type, or an entry under `constraints` or `request_fields`, that it doesn't know.
- `features` is a convenience, never a reason to ignore a field: a field the host doesn't support is still `unsupported_parameter` (§4.1).

## 4.4 Streaming

Endpoints that support `"stream": true` answer with `text/event-stream` (server-sent events), as the OpenAI API does: `data: {json}` lines, ending with `data: [DONE]`.

**Queue events.** If the request carries the header `OML-Queue-Events: 1`, the host MAY send queue feedback while the request waits, as SSE **comment** lines, which every conforming SSE parser ignores:

```
: oml-queue {"position":3,"estimated_wait_ms":12000}
```

The JSON has the same fields as `GET /oml/v0/queue` entries ([05-jobs-and-queue.md §5.3](05-jobs-and-queue.md#53-queue-feedback)).

For streamed audio (`POST /v1/audio/speech` with `"stream": true`), the body is the audio itself in the requested format, sent as it is produced; queue feedback is then available only from `GET /oml/v0/queue`.

## 4.5 Chat (OpenAI-compatible subset)

`POST /v1/chat/completions` accepts this subset of the OpenAI Chat Completions request:

| Field | Support |
|---|---|
| `model` | REQUIRED; a model id or capability id (§4.2). |
| `messages` | REQUIRED. Roles `system`, `developer` (treated as `system`), `user`, `assistant`, `tool`. Content is a string or an array of parts: `text`, and `image_url` (data URLs only; `vision` capability required). An `image_url` part sent to a capability that is not `vision` is `outside_grant`, with `oml.capability` naming the capability. |
| `stream`, `stream_options.include_usage` | Supported. |
| `max_completion_tokens` (and the older `max_tokens`) | Supported. |
| `temperature`, `top_p`, `stop`, `seed`, `presence_penalty`, `frequency_penalty` | Supported; a host MAY answer `unsupported_parameter` for `presence_penalty` and `frequency_penalty` if its runtime lacks them. |
| `response_format` | `text`, `json_object`, `json_schema`; JSON formats need the `json_output` constraint in the grant, and without it are `outside_grant` (`param` is `response_format`). |
| `tools`, `tool_choice`, `parallel_tool_calls` | Function tools only, and only if the grant's capability has `tool_calls`; without it they are `outside_grant` (`param` names the field). The **app** runs its tools; the host never runs them. |
| `n` | Only `1`; another value is `unsupported_parameter` (`param` is `n`). |
| `user`, `metadata`, `store` | Ignored. A host MUST NOT store a request because `store` is `true`. |
| Anything else (for example `logprobs`, `audio`, `modalities`, `web_search_options`) | `unsupported_parameter`. |

The response is an OpenAI-shaped `chat.completion` (or `chat.completion.chunk` events when streaming), with `usage` counts. `model` in the response is the model id that actually ran.

When streaming, each `data:` line is one `chat.completion.chunk` (`ChatCompletionChunk` in the OpenAPI file): `id` and `created` are the same in every chunk of a response, and each choice has a `delta` with the new part of the message and a `finish_reason` that stays `null` until its last chunk. With `stream_options.include_usage`, the last chunk before `data: [DONE]` has an empty `choices` and the `usage` counts; other chunks have `"usage": null`.

Remote image URLs (`http:` or `https:`) are refused with `unsupported_parameter`: the host does not fetch content from the internet for an app.

## 4.6 Embeddings

`POST /v1/embeddings` follows the OpenAI request: `model`, `input` (string or array of strings), `encoding_format` (`float` or `base64`), `dimensions` (only the model's native size, or a size the model supports). Token-array input is `unsupported_parameter`.

## 4.7 Audio

**Transcription.** `POST /v1/audio/transcriptions` takes `multipart/form-data` with `file`, `model`, and optionally `language`, `prompt`, `response_format` (`json`, `text`, `verbose_json`, `srt`, `vtt`), `temperature` and `timestamp_granularities[]` (`segment`, `word`; only if the grant's constraints allow). OML adds `diarize` (`true` or `false`), allowed if the grant's capability has `diarization`. Hosts MUST accept `audio/wav` (16-bit PCM) and list other accepted formats in `GET /oml/v0/capabilities`.

**Speech.** `POST /v1/audio/speech` takes JSON with `model`, `input` (text), `voice`, `response_format`, `speed`, and OML's `stream` (`true` or `false`) and `language`.

- `voice` is a voice id from the model's `voices` list in `GET /oml/v0/capabilities` (with a `text-to-speech` capability), or a cloned voice id from `GET /oml/v0/voices` (with the `voice-clone` capability that made it; `model` is then that capability's id or one of its models).
- `response_format` is a media type from the capability's `output_formats`, or one of OpenAI's short names (`wav`, `mp3`, `opus`, `flac`, `aac`, `pcm`) where the host supports it. Hosts MUST support `wav`, and it is the default (unlike OpenAI's API, where the default is `mp3`).
- Text longer than the host's limit for one request fails with `payload_too_large`; long text belongs in a job ([05-jobs-and-queue.md](05-jobs-and-queue.md)).

**Voices (voice-clone).** `POST /oml/v0/voices` takes `multipart/form-data` with `model`, `name`, one or more `reference` audio files, an optional `reference_text`, and an optional `consent` part (JSON) that carries whatever consent evidence the host asks for. The `consent` part is a v0.1 placeholder; its contents depend on [Q3](08-open-questions.md#q3-audio-profile-consent-rules-for-voice-cloning). It returns a voice id usable in `POST /v1/audio/speech`.

- A cloned voice belongs to the grant that made it. No other app can list or use it, and it is deleted when the grant ends ([01-pairing.md §1.6](01-pairing.md#16-revoking-and-ending-a-grant)).
- The host MUST NOT keep the reference audio after the voice is made unless the model needs it to speak, and MUST delete it with the voice.
- `DELETE /oml/v0/voices/{voice_id}` deletes the voice and anything kept for it.
- Whether the spec should require proof that the voice is the user's own, or audio watermarking, is open ([08-open-questions.md, Q3](08-open-questions.md#q3-audio-profile-consent-rules-for-voice-cloning)). In v0.1 a host MAY refuse a voice with `consent_required` and say in `message` what it needs.

## 4.8 Images

`POST /v1/images/generations` follows the OpenAI request: `model`, `prompt`, `n`, `size` (within the grant's `max_width` and `max_height`), `response_format` (only `b64_json`; `url` is `unsupported_parameter`). `POST /v1/images/edits` (multipart: `model`, `image`, optional `mask`, `prompt`, `n`, `size`, `response_format`) is available if the grant's `operations` include `edit`.

## 4.9 Errors

Errors use the OpenAI error shape, with OML details in `oml`:

```json
{
  "error": {
    "type": "capability_missing",
    "code": "capability_missing",
    "message": "Your computer has no embeddings model yet.",
    "param": null,
    "oml": { "capability": { "id": "search", "type": "embeddings" },
             "host_link": "examplehost://models/add?capability=embeddings" }
  }
}
```

| `type` | HTTP | Meaning | `oml` details |
|---|---|---|---|
| `invalid_request` | 400 | Malformed request. | |
| `unknown_endpoint` | 404 | A path this host doesn't serve, including an endpoint of a profile it doesn't implement ([07-conformance.md](07-conformance.md)). | |
| `method_not_allowed` | 405 | A path this host serves, with a method it doesn't accept there. The response carries an `Allow` header. | |
| `manifest_invalid` | 400 | The manifest breaks the schema or the rules in [03-manifest.md §3.1](03-manifest.md#31-what-the-manifest-is). | `param` points at the problem |
| `unsupported_parameter` | 400 | A field this host does not support. | `param` names it. |
| `pairing_failed` | 401 | Wrong proof, or an expired or cancelled offer. (A refusal or timeout after the proof is accepted is a pairing state, not an error: [01-pairing.md §1.3](01-pairing.md#13-the-pairing-exchange), step 7.) | |
| `offer_used` | 409 | Another device already used this offer. | |
| `grant_revoked` | 401 | The grant has ended. Pair again with a fresh offer. | |
| `invalid_key` | 401 | Only on the compatibility profile's listener: no client key, or one the host doesn't accept ([09-compatibility-profile.md §9.7](09-compatibility-profile.md#97-errors)). | |
| `outside_grant` | 403 | The request is outside the approved manifest or bound models, or over a job size limit. | `capability` where the refusal concerns one capability; `param` names the field where it concerns a field; `limit` where it concerns a limit ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits)) |
| `consent_required` | 403 | The host needs consent it doesn't have: consent evidence for a voice, or a widening asked again within 24 hours of a refusal. | `retry_after_ms` where it applies |
| `capability_missing` | 404 | No approved model can serve this capability. | `capability`; `host_link` where the host has one |
| `model_unavailable` | 503 | Bound models exist but can't run now (memory, host paused). | `reason`; `retry_after_ms` where known |
| `rate_limited` | 429 | A per-app limit was reached, or too many pairing attempts. | `limit`; `retry_after_ms` where known |
| `queue_busy` | 503 | The request sent `OML-Max-Wait`, and the estimated wait is longer, or the work would not start at once and the host has no estimate ([05-jobs-and-queue.md §5.1](05-jobs-and-queue.md#51-every-request-is-queued)). | `position`, `estimated_wait_ms` |
| `queue_full` | 503 | The host is not accepting more work from this app now. | `retry_after_ms` where known |
| `payload_too_large` | 413 | The request is over the host's size limit. | `max_bytes` |
| `job_not_found` | 404 | No such job for this grant, or no result for that segment. | |
| `cancelled` | 499 | The work was cancelled, by the app or by the user on the host. 499 is not a registered HTTP status; it is used here only for this case. | `cancelled_by` (`app` or `user`) |
| `internal` | 500 | The host failed. | |

A path the host serves for a capability the grant doesn't include (for example `/v1/audio/speech` on a host with the Audio profile, for an app granted only `chat`) is `outside_grant`, not `unknown_endpoint`. A host never answers `501`: an endpoint it hasn't implemented is one it doesn't serve.

**Required details.** A host MUST include the `oml` details, and `param`, that the table lists for a type. Those marked "where known", "where it applies" or "where the host has one" it MUST include when it has them, and otherwise leaves out.

**Order of checks.** When a request breaks more than one rule, the host MUST answer the error for the first of these checks that fails:

1. `unknown_endpoint`, then `method_not_allowed`: the path and the method;
2. `payload_too_large`: the request is over the host's size limit;
3. `invalid_request`: the request can't be read (not JSON, a wrong type, a missing required field);
4. `outside_grant`: the capability, the model, a grant constraint, or a job size limit (03 §3.4, §4.5, [05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits));
5. `capability_missing`: the capability is granted but no bound model can serve it (03 §3.6);
6. `unsupported_parameter`: a field the host doesn't support (§4.1);
7. `rate_limited`: a per-app request limit ([05-jobs-and-queue.md §5.4](05-jobs-and-queue.md#54-per-app-limits));
8. `model_unavailable`, then `queue_full`, then `queue_busy`: whether the work can be queued now ([05-jobs-and-queue.md §5.1](05-jobs-and-queue.md#51-every-request-is-queued)).

`grant_revoked` comes before all of these: it depends only on the connection ([02-transport.md §2.6](02-transport.md#26-requests-on-the-connection)). On the compatibility profile's listener, `invalid_key` comes first of all ([09-compatibility-profile.md §9.7](09-compatibility-profile.md#97-errors)).

`Retry-After` (seconds) accompanies `rate_limited`, `queue_full` and `model_unavailable` where the host can estimate it. A host MUST NOT put the user's data, other apps' data, or file paths into error messages.

## 4.10 Versions, features and extensions

**Numbering.**

- A version is `MAJOR.MINOR`. From 1.0, a minor version only adds; anything that breaks needs a new major version.
- **Breaking:** removing or renaming an endpoint, field, capability type, constraint or error type; changing what a value means; making something optional required; adding a requirement that existing apps or hosts would fail.
- **Not breaking:** adding an optional request field, a response field, an endpoint, a capability type, a constraint, an error type, a profile, or a `paused_reason`. The rules for apps in §4.1 keep these safe.
- **Drafts.** Before 1.0, every `0.N` draft may break the one before, so drafts are named by their whole number.

**Agreeing on a version.**

- The ALPN identifier carries the major version, or the whole draft number before 1.0 ([02-transport.md §2.1](02-transport.md#21-iroh-over-quic)).
- OML's own paths follow the major version: `/oml/v0/…` for every draft, `/oml/v1/…` from 1.0. The OpenAI-compatible `/v1/…` paths keep their names (§4.1).
- `versions` in host information (§4.3) lists one entry per major version the host speaks, with its minor version, for example `["1.3"]` (`["0.1"]` for this draft). A host that implements `1.3` implements every earlier `1.x`.
- The manifest's `oml` gives the oldest minor version the app needs ([03-manifest.md §3.1](03-manifest.md#31-what-the-manifest-is)).
- There is no separate handshake request: the ALPN identifier and host information are enough.

**Extensions.**

- **Names.** Vendor extensions are named `x-<vendor>-<name>`: capability types, constraints, request and response fields, and `paused_reason` values. Extension endpoints live under `/oml/x/<vendor>/…`. `<vendor>` is lowercase letters and digits. A vendor SHOULD add its name to [EXTENSION-VENDORS.md](../EXTENSION-VENDORS.md) so that two vendors don't pick the same one; the list is first come, first served, not an approval.
- **No silent ignoring still holds.** An extension a host doesn't know is treated like anything else it doesn't know:
  - in a request: `unsupported_parameter` (§4.1);
  - in a manifest, as a capability type: rejected if `required`, otherwise left out and shown on the approval screen ([03-manifest.md §3.2](03-manifest.md#32-capability-types));
  - in a manifest, as a constraint: the capability is one the host can't meet ([03-manifest.md §3.3](03-manifest.md#33-constraints)), since a constraint narrows what the app needs;
  - in a manifest, as any other member (top level, `app` or a capability): ignored, and never grants anything ([03-manifest.md §3.1](03-manifest.md#31-what-the-manifest-is));
  - in a response: apps ignore it (§4.1).
- **Promotion.** Once two independent implementations use an extension in the same way, it MAY be added to this specification in a minor version, without the `x-` prefix. For the rest of that major version, a host that supported the `x-` name SHOULD accept both names.
