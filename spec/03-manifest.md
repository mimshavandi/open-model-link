# 3. The app manifest and capabilities

> **Status: v0.1 draft.**

## 3.1 What the manifest is

The manifest is a JSON document in which the app declares **what it needs**: the capabilities it will use, with constraints. The app sends it when it pairs ([01-pairing.md §1.3](01-pairing.md#13-the-pairing-exchange)). The user approves it on the host, and it then bounds the grant for as long as the grant lives.

The JSON Schema is [schemas/manifest.schema.json](../schemas/manifest.schema.json). A host MUST also reject, with `manifest_invalid`, a manifest that:

- does not validate against the schema, or is not I-JSON. Validating means checking the schema's assertions; `format` is an annotation in JSON Schema 2020-12 and is not checked. What a value must look like is given by assertions instead: `app.url` by its `pattern`, an `https://` URL with a host name, an optional port, and no user name or spaces;
- uses the same capability `id` twice;
- has a `long-render` whose `for` names an id that is not in the manifest, or names another `long-render`;
- marks as `required` a capability of a type the host does not know (§3.2);
- has an `oml` whose major version, or whole draft number before 1.0, differs from the one the connection's ALPN identifier carries ([02-transport.md §2.1](02-transport.md#21-iroh-over-quic)); `param` is `oml`.

**Fields a host doesn't know.** A host MUST ignore a top-level member it doesn't know, and a member named `x-…` in `app` or in a capability ([04-api.md §4.10](04-api.md#410-versions-features-and-extensions)). An ignored member MUST NOT grant, widen or change anything: the grant is decided only by the members this chapter defines. Inside the objects it defines, the schema stays strict, so any other unknown member is `manifest_invalid`. A constraint the host doesn't know, `x-` or not, is not ignored but counts as unmet (§3.3).

`oml` is the oldest version of this specification the manifest needs. While this is a draft it is `0.1` exactly. From 1.0 it is the oldest minor version the app needs, for example `"1.2"`, and a host on an older minor version of the same major version treats what it doesn't know by the rules for unknown types and constraints (§3.2, §3.3; [04-api.md §4.10](04-api.md#410-versions-features-and-extensions)).

```json
{
  "oml": "0.1",
  "app": {
    "name": "Pocket Notes",
    "developer": "Example Studio",
    "version": "1.4.0",
    "url": "https://example.com/pocket-notes"
  },
  "purpose": "Answers questions about your notes and drafts replies, using the models on your computer.",
  "capabilities": [
    {
      "id": "assistant",
      "type": "chat",
      "required": true,
      "purpose": "Answers questions and drafts text.",
      "constraints": { "languages": ["en", "de"], "min_context_tokens": 16000 }
    },
    {
      "id": "search",
      "type": "embeddings",
      "required": false,
      "purpose": "Finds the notes that match your question.",
      "constraints": { "min_input_tokens": 512 }
    },
    {
      "id": "digest",
      "type": "long-render",
      "required": false,
      "purpose": "Summarises a whole notebook while your computer is idle.",
      "constraints": { "for": ["assistant"], "max_job_hours": 2 }
    }
  ]
}
```

## 3.2 Capability types

v0.1 starts with this taxonomy. Each capability in a manifest has a `type`, an `id` unique within the manifest (letters, digits and `-`, at most 32 characters), a `purpose` shown to the user, `required` (default `false`) and `constraints`.

| Type | What the app gets | API ([04-api.md](04-api.md)) |
|---|---|---|
| `chat` | Text generation from messages. | `POST /v1/chat/completions` |
| `vision` | Chat that accepts images as input. | `POST /v1/chat/completions` with image parts |
| `embeddings` | Vectors for text. | `POST /v1/embeddings` |
| `speech-to-text` | Transcription of audio. | `POST /v1/audio/transcriptions` |
| `text-to-speech` | Speech from text, in the host's voices. | `POST /v1/audio/speech` |
| `voice-clone` | A new voice made from reference audio, then used for speech. Speech with a cloned voice is authorised by this capability, not by `text-to-speech`. | `POST /oml/v0/voices`, then `POST /v1/audio/speech` |
| `image` | Images from a prompt, and optionally image edits. | `POST /v1/images/generations`, `POST /v1/images/edits` |
| `music` | Music or song audio from a description and optional lyrics. | Jobs only |
| `long-render` | Long work as jobs: split into segments, queued, resumable. | `POST /oml/v0/jobs` |

`long-render` is different from the others: it names, in `constraints.for`, the ids of other capabilities in the same manifest whose work may run as jobs. `music` work always runs as a job, so a manifest that asks for `music` SHOULD also ask for `long-render` with `music` in its `for` list; a host MAY treat it as implied.

New types come in revisions of this specification, or as vendor extensions named `x-<vendor>-<name>` ([04-api.md §4.10](04-api.md#410-versions-features-and-extensions)). A host MUST reject a manifest with a `type` it doesn't know, extension or not, if that capability is `required` (`manifest_invalid`); otherwise it MUST leave that capability out and say so on the approval screen.

## 3.3 Constraints

Constraints narrow which models can serve a capability. Every constraint is OPTIONAL in the manifest. A constraint the host does not understand, including a vendor extension (`x-<vendor>-<name>`, [04-api.md §4.10](04-api.md#410-versions-features-and-extensions)), MUST NOT be treated as met. The capability then matches no model, and the approval screen shows the constraint as "not understood by this host".

**Common to every type**

| Constraint | Meaning |
|---|---|
| `languages` | BCP 47 language tags the model must handle. |
| `allow_remote` | Default `false`. If `false`, only models that run on the host's own machine match. If `true`, the host MAY also offer models it reaches over the network (for example a cloud service the user configured), and the approval screen MUST say which models run elsewhere and where. |

**Per type**

| Type | Constraints |
|---|---|
| `chat`, `vision` | `min_context_tokens`; `tool_calls` (bool); `json_output` (bool: JSON object or JSON Schema output); `image_input_formats` (vision: for example `["image/png","image/jpeg"]`) |
| `embeddings` | `dimensions` (exact); `min_input_tokens` |
| `speech-to-text` | `timestamps` (`"none"`, `"segment"`, `"word"`); `diarization` (bool); `streaming` (bool); `input_formats` |
| `text-to-speech` | `streaming` (bool); `output_formats` (for example `["audio/wav","audio/ogg; codecs=opus"]`); `min_sample_rate_hz` |
| `voice-clone` | `min_reference_seconds`, `max_reference_seconds`; `output_formats` |
| `image` | `max_width`, `max_height`; `operations` (`["generate"]`, `["generate","edit"]`) |
| `music` | `max_duration_seconds`; `vocals` (bool); `lyrics` (bool) |
| `long-render` | `for` (required: capability ids); `max_job_hours`; `background` (bool: may run while no app is connected) |

## 3.4 The manifest bounds the grant

- **The app can never use anything outside its manifest.** A host MUST check every request, not only at pairing:
  - a capability that is not in the grant (never asked for, or refused by the user), or a model id not bound to the capability, gives `outside_grant`. So does a `model` that is neither a model id bound to the grant nor a capability id of its manifest, whether or not the host has a model by that name, so that an app can't learn which models the host has outside its grant ([06-security-and-privacy.md](06-security-and-privacy.md));
  - a capability in the grant that has no model bound, or whose bound models were removed, gives `capability_missing` (§3.6).
- **Narrowing is immediate.** A new manifest sent to `POST /oml/v0/grant/manifest` that **only removes capabilities or `wake`**, and changes nothing else, takes effect at once. Removing `wake` turns the hook off and deletes the token (§3.7). The host MAY tell the user.
- **Everything else is widening and needs fresh consent:** a new capability, any change to a capability's `type`, `purpose` or constraints, any change to `app.name`, `app.developer` or `purpose`, and adding `wake` or changing its URL (§3.7). The host answers `202 Accepted` with a `pending_id`, and asks the user with the same screen as pairing ([01-pairing.md §1.4](01-pairing.md#14-the-approval-screen)), showing what changes. The grant's `pending_manifest` shows the state; unlike a pairing `pending_id`, this one is not polled on its own. Until the user approves, the old grant applies unchanged.
- **No prompt flooding.** A grant has at most one pending widening; a new one replaces it. After the user refuses a widening, the host MUST NOT ask again for 24 hours and answers `consent_required` with `retry_after_ms` in the meantime.
- **The user can narrow a grant at any time** on the host: unbind a model, remove a capability, lower a limit or turn the wake hook off. The app sees the change in `GET /oml/v0/grant` and in errors.
- **Removing a capability**, by the app or the user, cancels that capability's queued and running work and deletes what belongs to it, such as its cloned voices and job results.

## 3.5 Matching models to capabilities

- At pairing, for each capability, the host lists **only the models that meet all its constraints**. It MUST NOT offer a model that doesn't, even when no model matches.
- Each listed model shows its **fit** on this machine (below), so the user can pick one that will run well.
- The user binds one or more models to each capability. The app addresses them by model id, or by the capability's manifest `id` (the host then picks among the bound models, [04-api.md §4.2](04-api.md#42-models-and-capabilities)).

**Fit** describes how well a model suits this machine, as the host estimates it:

| Field | Meaning |
|---|---|
| `rating` | `good` (runs comfortably), `tight` (runs, but uses most of the memory or is slow), `too_large` (will not run here), `unknown`. |
| `memory_required_bytes` | Estimated memory to load and run the model. |
| `memory_available_bytes` | Memory the host can give models now. |
| `speed` | `tokens_per_second` for text, or `realtime_factor` for audio (seconds of audio per second of compute; above 1 is faster than real time). |
| `measured` | `true` if `speed` comes from a measurement on this machine, `false` if it is an estimate. |

Models rated `too_large` MUST NOT be offered at pairing.

## 3.6 A missing capability

**A host never downloads, installs or enables a model because an app asked.** Only the user adds models, in the host's own interface.

When a capability is in the grant but no bound model can serve it, because none matched at pairing or the bound model was removed, the host answers with the typed error **`capability_missing`** ([04-api.md §4.9](04-api.md#49-errors)), which carries:

- the capability `type` and manifest `id`;
- `host_link`: a URL that opens the host's own screen for adding a model for that capability, where the host has one (for example a custom-scheme link registered by the host). It is meant to be opened on the host's computer, and MAY do nothing elsewhere;
- a short `message` the app can show, such as "Your computer has no text-to-speech model yet. Open the host on your computer to add one."

The host MAY also show a notice in its own interface that an app is missing a capability. It MUST NOT start a download from that notice without the user choosing to.

## 3.7 The wake hook

An app that wants to be woken when its jobs end ([05-jobs-and-queue.md §5.5](05-jobs-and-queue.md#55-waking-an-app-optional)) adds `wake` to its manifest, with the URL of its developer's wake server:

```json
{
  "oml": "0.1",
  "app": { "name": "Pocket Notes", "developer": "Example Studio" },
  "purpose": "Answers questions about your notes and drafts replies, using the models on your computer.",
  "capabilities": [
    {
      "id": "assistant",
      "type": "chat",
      "required": true,
      "purpose": "Answers questions and drafts text."
    }
  ],
  "wake": { "url": "https://wake.example.com/oml" }
}
```

- `wake.url` follows the rule for `app.url` (§3.1): an `https://` URL with a host name, an optional port, and no user name or spaces.
- The approval screen shows the hook as its own line, off unless the person turns it on, in plain words: the app's developer will learn when something this app asked for has changed, and this computer's internet address ([01-pairing.md §1.4](01-pairing.md#14-the-approval-screen)). Left off, the grant has no wake hook, and the rest of the manifest is approved as usual.
- A host that doesn't implement the hook doesn't show it, and the grant has none.
