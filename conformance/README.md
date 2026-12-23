# Open Model Link conformance suite

> **Status: first version, for the v0.1 draft.** It covers part of the Core and Chat profiles. Everything it does not cover stays self-declared ([spec/07-conformance.md](../spec/07-conformance.md)).

The suite has two parts:

- **Static checks** need no host. They check the manifest schema and the rules in [spec/03-manifest.md §3.1](../spec/03-manifest.md#31-what-the-manifest-is) that the schema can't express, that [schemas/openapi.yaml](../schemas/openapi.yaml) parses and is sound, and that the JSON examples in the spec text match the schemas.
- **Host checks** send requests to a running host and check its answers against the spec text and the component schemas in `schemas/openapi.yaml`.

It is written in Python (3.11 or later) with pytest. It can run against any host implementation that offers the test mode described below. It ships with a small stub host, used only to test the suite itself.

## Contents

- [Running it](#running-it)
- [The loopback test binding](#the-loopback-test-binding) (testing only, not part of the protocol)
- [The grants fixture](#the-grants-fixture)
- [Test-mode controls](#test-mode-controls)
- [The transport interface](#the-transport-interface)
- [Coverage](#coverage)
- [Spec questions found](#spec-questions-found)
- [Layout](#layout)

## Running it

Install the pinned dependencies (jsonschema, PyYAML, pytest) in a virtual environment:

```sh
cd conformance
python3 -m venv .venv && . .venv/bin/activate   # or a venv outside the repo
pip install -r requirements.txt
```

**Static checks only:**

```sh
python -m pytest tests/static
```

**Against your host.** Start your host in test mode on a loopback address, with the grants from a grants fixture (see below), then:

```sh
python -m pytest --host-url http://127.0.0.1:8765 --grants path/to/grants.json
```

| Option | Meaning |
|---|---|
| `--host-url` | Where the host under test listens, in test mode. With the loopback binding: `http://127.0.0.1:PORT` or `http://[::1]:PORT`, with an explicit port. Any other address is refused, including host names such as `localhost` and other `127.x.x.x` addresses. |
| `--grants` | The grants fixture the host was started with. Default: `fixtures/grants.json`. |
| `--transport` | How to reach the host. Only `loopback` exists today. |
| `--controls-url` | Where the optional test-mode controls are. Default: `--host-url`. |
| `--stub` | Start the stub host inside the pytest process and test it. |

Without `--host-url` or `--stub`, the host checks are skipped. Skipped tests always print their reason (`-rs` is on by default).

Start the host fresh before each run. The revocation tests end two grants, and they stay ended.

**Against the stub host:**

```sh
python -m stub_host --test-mode --grants fixtures/grants.json --port 8765 &
python -m pytest --host-url http://127.0.0.1:8765 --grants fixtures/grants.json
```

or, in one step, `python -m pytest --stub`. CI runs both the static checks and the full suite against the stub ([.github/workflows/conformance.yml](../.github/workflows/conformance.yml)).

**The stub host is not an implementation of Open Model Link, and it is not a host.** It has no pairing, no transport, no real models and no real queue. It answers the Core and Chat endpoints with a deterministic echo "model", so that the suite has something to run against. Do not copy it, and never make it reachable by real apps. It binds to `127.0.0.1` by default; pass `--bind ::1` for IPv6.

## The loopback test binding

**This binding is for testing only. It is not part of the protocol.** The real OML transport is one HTTP/1.1 exchange per QUIC stream on an iroh connection, where the authenticated app endpoint id selects the grant ([spec/02-transport.md §2.6](../spec/02-transport.md#26-requests-on-the-connection)). In v0.1 there is no other binding. The suite does not speak iroh yet, so it uses this binding instead.

How it works:

- Plain HTTP/1.1 on `127.0.0.1` or `::1`. Only these two IP literals are accepted; host names, `localhost` included, are refused, because a name can resolve elsewhere.
- The calling app's endpoint id (64 lowercase hex characters) goes in the header `OML-Test-App`. It stands in for the authenticated endpoint id of a real connection.
- One TCP connection carries one exchange (`Connection: close`), as one QUIC stream does. Closing the connection cancels the request.
- `Host` is the loopback address and port, not the host's endpoint id.
- Where the real transport closes a connection "at once, without an answer", the host closes the TCP connection without writing a response.

A host must accept this binding only in an explicit test mode, and:

- only when bound to a loopback address, never on another interface;
- never in a normal run, and never at the same time as real pairing and real grants;
- closing without an answer any request that has no `OML-Test-App` header, carries an `Origin` header (browsers), or has a `Host` header that is not its loopback address and port (against DNS rebinding);
- with grants only from a grants fixture (below).

The `OML-Test-App` header is not authentication. It is only an assertion: any process on the same computer can send it and act as any app.

**A released or production host must not ship, enable or expose the loopback test binding or the `/oml-test/v0/` controls. They belong only in test builds or an explicit test mode, never reachable by real apps.**

The suite's binding checks (`tests/host/test_loopback_binding.py`) check the rule on refused requests above.

## The grants fixture

Pairing can't be tested over the loopback binding. So the host under test loads its grants at start, from a JSON file the suite provides: [fixtures/grants.json](fixtures/grants.json). Its format is checked by [oml_conformance/grants.schema.json](oml_conformance/grants.schema.json):

```json
{
  "format": "oml-conformance-grants/0.1",
  "description": "optional free text",
  "grants": {
    "primary": {
      "app_id": "<64 hex: the app's endpoint id>",
      "manifest": { "...": "the manifest the user approved" },
      "capabilities": { "chat-main": ["echo-1"], "chat-unbound": [] },
      "limits": { "...": "the Limits object of openapi.yaml" },
      "expires_at": null
    },
    "other": { "...": "..." },
    "revoke-self": { "...": "..." },
    "revoke-user": { "...": "..." }
  },
  "no_grant_app_id": "<64 hex: an endpoint id with no grant>"
}
```

- `manifest` must pass the manifest checks.
- `capabilities` maps each **approved** capability id to the model ids the user bound to it, possibly none. A manifest capability not listed here was refused by the user, and is not in the grant.
- `limits` are the per-app limits ([spec/05-jobs-and-queue.md §5.4](../spec/05-jobs-and-queue.md#54-per-app-limits)).
- The host treats each grant as approved at start, with its own host id and a `grant_id` of its choosing.

The four grants have fixed roles:

| Role | Must have | Used for |
|---|---|---|
| `primary` | A chat capability with a bound model. Optional: an approved chat capability with no model (tests `capability_missing`), a refused chat capability (tests `outside_grant`), an embeddings capability with a bound model (runs the embeddings checks), a vision capability with a bound model. | Most host checks. |
| `other` | A chat capability bound to a model that `primary` does not have. No embeddings capability. | Grant boundaries: `outside_grant`, per-app grants, models and queue. |
| `revoke-self` | A chat capability with a bound model. | The app ends its own grant (`DELETE /oml/v0/grant`). |
| `revoke-user` | A chat capability with a bound model. | The user revokes the grant (the `revoke` control). |

To test another host, copy `fixtures/grants.json`, replace the model ids (`echo-1`, `echo-2`, `echo-embed-1`) with models your host has, and drop the `embed` capability if it has no embeddings model. The app ids are made up; they are not real keys. The suite refuses a fixture that breaks these rules, and says why.

## Test-mode controls

Two states can't be reached through the protocol: a busy queue, and the user revoking a grant on the host. A host MAY offer these controls in test mode, under `/oml-test/v0/` on the same loopback address. They are not part of the protocol, they carry no `OML-Test-App` header, and they must not exist outside test mode. Tests that need a control the host doesn't offer are skipped, with the reason.

| Request | Effect |
|---|---|
| `GET /oml-test/v0/controls` | `200` with `{"controls": ["queue-hold", "revoke"]}`, listing the controls offered. |
| `POST /oml-test/v0/queue-hold` with `{"estimated_wait_ms": 60000, "position": 1}` | `204`. From now on, new app work waits behind simulated work until released. The host estimates the wait as `estimated_wait_ms`; `null` means it has no estimate. `position` is the position it reports. |
| `DELETE /oml-test/v0/queue-hold` | `204`. Release the hold; waiting work runs. |
| `POST /oml-test/v0/revoke` with `{"app_id": "<64 hex>"}` | `204`. Act as the user revoking that app's grant ([spec/01-pairing.md §1.6](../spec/01-pairing.md#16-revoking-and-ending-a-grant)). |

Revocation is tested in two ways: `revoke-self` ends its own grant with `DELETE /oml/v0/grant`, which is part of the protocol and needs no control; `revoke-user` is revoked through the `revoke` control.

## The transport interface

All app traffic goes through a `Transport` ([oml_conformance/transport.py](oml_conformance/transport.py)):

```python
class Transport(ABC):
    name: str
    def open(self, app_id: str | None, request: Request, timeout: float) -> Response: ...
    def close(self) -> None: ...
```

- `Request` holds `method`, `path`, `headers` and `body` (bytes) of one HTTP/1.1 request.
- `open` sends it as the app whose endpoint id is `app_id`, and returns a `Response` with `status`, `headers` (lower-case names), `read()` for the whole body, `iter_lines()` for streamed bodies, and `close()`, which cancels the exchange.
- If the host closes without answering, `open` raises `NoResponse`. Tests rely on this to check "closes at once, without an answer".
- `app_id=None` means no app identity. Only binding checks use it.

Today the only implementation is `LoopbackTestTransport`. **An iroh transport adapter will come later.** It must implement the same interface:

- hold one endpoint key per app endpoint id the suite uses, and connect to the host's endpoint id with ALPN `oml/0.1`, with no 0-RTT data;
- for each `open`, open a new bidirectional QUIC stream, write the HTTP/1.1 request with `Host` set to the host's endpoint id, and read the response from the same stream;
- decode chunked transfer coding for streamed responses;
- map a closed connection or a reset stream with no response to `NoResponse`, and `close()` to resetting the stream.

With such an adapter the grants fixture would carry real app endpoint ids, so the host can load grants for keys the adapter holds. Adding the adapter needs the iroh dependency, which is not added yet. Pairing over the real transport would then become testable too.

## Coverage

Profiles and requirements from [spec/07-conformance.md](../spec/07-conformance.md), and where the suite checks them. "Not covered" means self-declared.

### Static checks (`tests/static/`)

| What | Spec |
|---|---|
| Valid and invalid manifest fixtures against `manifest.schema.json` | 03 §3.1–3.3 |
| Rules the schema can't express: duplicate capability ids; `long-render` `for` naming a missing id or another `long-render`; a `required` capability of an unknown type; I-JSON (duplicate member names, lone surrogates, integers beyond 2^53−1) | 03 §3.1–3.2, 01 §1.3 |
| The manifest example in the spec passes every check | 03 §3.1 |
| `openapi.yaml` parses as OpenAPI 3.1; component schemas are valid JSON Schema 2020-12; every `$ref` resolves; every operation has an `operationId` and an error response | 04 |
| Schema examples in `openapi.yaml` validate | – |
| JSON examples in the spec text match the schemas: capabilities (04 §4.2), error (04 §4.9), job request (05 §5.2.1), job (05 §5.2.2), queue (05 §5.3) | 04, 05 |
| `ErrorBody.type` lists exactly the error types of the §4.9 table | 04 §4.9 |

### Host checks (`tests/host/`)

| Requirement | Profile | Spec | Status |
|---|---|---|---|
| `GET /oml/v0/host` matches `HostInfo`; lists `0.1` and `core` | Core | 04 §4.3, 07 §7.1 | Covered |
| `GET /oml/v0/grant` matches `Grant` and the approved grant: capabilities, bound models, limits, `manifest_digest` = SHA-256(JCS(manifest)) | Core | 01 §1.5 | Covered |
| Each app sees its own grant and models | Core | 02 §2.6, 04 §4.2 | Covered |
| `GET /oml/v0/capabilities`: approved capabilities only, bound models, `missing` when none bound | Core | 04 §4.2 | Covered |
| `GET /v1/models`: the models bound to this grant | Core | 04 §4.2 | Covered |
| `GET /oml/v0/queue` matches `QueueState` | Core | 05 §5.3 | Covered |
| An endpoint id with no grant gets no answer | Core | 02 §2.6 | Covered (over the loopback binding) |
| `grant_revoked` after the app ends its grant | Core | 01 §1.6 | Covered |
| `grant_revoked` after the user revokes; queued work is cancelled | Core | 01 §1.6 | Covered if the host offers the controls |
| Error bodies: shape (`ErrorResponse`), HTTP status per type, no file paths in messages | Core | 04 §4.9 | Covered for every error the suite triggers: `invalid_request`, `unsupported_parameter`, `outside_grant`, `capability_missing`, `queue_busy`, `payload_too_large`, `grant_revoked` |
| Chat completion by capability id and by model id; supported and ignored fields accepted; all roles | Chat | 04 §4.2, §4.5 | Covered |
| `unsupported_parameter` for unknown fields and for fields named as unsupported | Chat | 04 §4.1, §4.5, 07 §7.2.4 | Covered (top-level fields) |
| Remote image URLs refused | Chat | 04 §4.5 | Covered if the fixture has a vision capability |
| `outside_grant`: refused capability, model bound to another app, capability not in the manifest (an embeddings model of the host, asked for by `other`, whose manifest has no embeddings) | Chat | 03 §3.4 | Covered; the last needs an embeddings model in `primary` |
| `capability_missing` with the capability id and type | Chat | 03 §3.6 | Covered |
| Streaming: `text/event-stream`, `data:` events, `chat.completion.chunk`, ends with `data: [DONE]`; `include_usage` | Chat | 04 §4.4, §4.5 | Covered |
| `queue_busy` at once when the estimate exceeds `OML-Max-Wait` | Chat | 05 §5.1, 07 §7.2.5 | Covered if the host offers `queue-hold` |
| `null` estimate when the host has none | Chat | 05 §5.3, 07 §7.2.6 | Covered if the host offers `queue-hold` |
| Queue shows only this app's work | Chat | 05 §5.3 | Covered if the host offers `queue-hold` |
| Queue events as SSE comments, if sent | Chat | 04 §4.4 | Covered if the host offers `queue-hold` and sends them (a MAY) |
| Embeddings: string and array input, base64, unknown field, token-array input refused | Chat | 04 §4.6 | Covered if the fixture has an embeddings capability |
| `GET /oml/v0/jobs`, `job_not_found` | Jobs | 05 §5.2.3, 04 §4.9 | Covered if the host claims Jobs |
| The rest of Jobs, Audio and Media | Jobs, Audio, Media | 04 §4.7–4.8, 05 | Skeletons, skipped: not yet covered |

### Not covered (self-declared)

Each item below is also listed as a skipped test in `tests/test_not_covered.py`.

| Requirement | Why |
|---|---|
| Pairing: offer, proof, `POST /oml/v0/pair`, offer use, rate limits (07 §7.1 Core, 01 §1.2–1.3) | Needs the real transport. |
| The check phrase (01 §1.3) | Needs the real transport. |
| The approval screen (01 §1.4), 07 §7.2.3 | User interface. |
| The transport: iroh, ALPN, no 0-RTT, `Host` as endpoint id (02 §2.1, §2.6) | Needs the real transport. |
| Same-network path with no relay or outside server, local discovery, relays, rules on outside services (02 §2.2–2.5), 07 §7.2.1 | Needs the real transport and network setup. |
| 07 §7.2.2: no model download because an app asked | An absence of action; not observable over the API. |
| 07 §7.2.7: results and voices deleted when the grant ends | Needs Audio or Jobs checks. |
| 07 §7.2.8 and most of 06 | Host internals. |
| Manifest updates: narrowing and widening (03 §3.4) | Not yet covered. |
| Per-app limits: `rate_limited`, `queue_full` (05 §5.4) | Not yet covered. |
| Cancelling by closing the stream (02 §2.6) | Not observable over the loopback binding. |

## Spec questions found

Where the spec text does not say what a host must do, the suite does not guess. It skips the check, or checks only what the text says. These questions came up while writing it:

1. **`OML-Max-Wait` with no estimate.** 05 §5.1 says a host MUST answer `queue_busy` if it estimates a longer wait than `OML-Max-Wait`. It does not say what to do when the host has no estimate. Hold the request, or answer `queue_busy` with `estimated_wait_ms: null`? The test is skipped.
2. **"At once" is not defined** (05 §5.1, 01 §1.6). The suite reads it as "within 2 seconds" for `queue_busy`, and allows 5 seconds for a queued request to end after revocation.
3. **What a queued request receives when its grant is revoked.** 01 §1.6 says the host closes the app's connections and cancels its work. The waiting exchange could get no answer, `grant_revoked`, or `cancelled` (499, with `cancelled_by: user`). The suite only checks that it does not complete.
4. **How long `grant_revoked` is answered.** 01 §1.6 says the host MUST refuse every new request with `grant_revoked`, but also that it MAY keep the ended grant's `app_id` for up to 30 days to do so, and 02 §2.6 says other connections are closed without an answer. The suite checks only requests sent right after the grant ends.
5. **A `model` that is neither a model id nor a capability id of the manifest.** 03 §3.4 gives `outside_grant` for "a model id not bound to the capability", but an unknown string may also be `invalid_request`. The suite tests only a model that exists but is bound to another app.
6. **Errors for missing grant constraints.** 04 §4.5 says JSON response formats "need the `json_output` constraint" and tools need `tool_calls`, but not which error a host answers when they are missing (`outside_grant` or `unsupported_parameter`). Not tested.
7. **`n` other than 1.** 04 §4.5 says "Only `1`" but not which error. Not tested.
8. **Order of checks.** When a request breaks two rules (for example an image part sent to a capability that is not `vision`, or an unknown field together with a model outside the grant), the spec does not say which error wins. The suite sends requests that break one rule at a time.
9. **Nested unknown fields.** 04 §4.1 "no silent ignoring" does not say whether it applies inside objects (`messages[]` items, `stream_options`). The suite tests top-level fields only.
10. **Unknown paths.** There is no error type, or status, for a path a host does not serve, for example `/v1/audio/speech` on a host without Audio. The stub answers `invalid_request`; the suite does not test it.
11. **No schema for streamed chunks.** `openapi.yaml` has no `chat.completion.chunk` schema. The suite checks the chunk shape by hand (`object`, `id`, `created`, `model`, `choices[].index`, `choices[].delta`, `finish_reason`).
12. **Which `oml` details are required.** The §4.9 table lists `oml` details per type, without MUST. The suite requires them only where the text says the error "carries" them: `capability` for `capability_missing` (03 §3.6), and `position` and `estimated_wait_ms` for `queue_busy` (05 §5.1). Elsewhere it checks them only when present.
13. **`basis` when the estimate is `null`.** The 05 §5.3 example shows `"basis": null` next to a `null` estimate, but the text doesn't require it. Not tested.

## Layout

| Path | What |
|---|---|
| `requirements.txt` | Pinned dependencies. |
| `conftest.py`, `pytest.ini` | Options and shared fixtures. |
| `oml_conformance/transport.py` | The `Transport` interface and the loopback test binding. |
| `oml_conformance/client.py` | A client per app, and error checks per §4.9. |
| `oml_conformance/schemas.py` | Loads the manifest schema and `openapi.yaml`; validates against component schemas. |
| `oml_conformance/manifest_rules.py` | Manifest rules the schema can't express, and I-JSON checks. |
| `oml_conformance/jcs.py` | JSON Canonicalization Scheme (RFC 8785), for `manifest_digest`. |
| `oml_conformance/sse.py` | A server-sent events parser. |
| `oml_conformance/grants.py`, `grants.schema.json` | The grants fixture format. |
| `oml_conformance/controls.py` | The optional test-mode controls. |
| `fixtures/` | The grants fixture and manifest fixtures (`invalid/cases.json` says why each invalid one is invalid). |
| `tests/static/` | Checks that need no host. |
| `tests/host/` | Checks against a running host, marked by profile. |
| `tests/test_not_covered.py` | Requirements the suite does not test, listed as skipped. |
| `plans/` | Test plans for profiles not yet covered: [Jobs](plans/jobs.md). |
| `stub_host/` | The stub host (standard library only). Not an implementation of OML. |
