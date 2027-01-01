# Open Model Link conformance suite

> **Status: first version, for the v0.1 draft.** It covers part of the Core and Chat profiles. Everything it does not cover stays self-declared ([spec/07-conformance.md](../spec/07-conformance.md)).

The suite has two parts:

- **Static checks** need no host. They check the manifest schema and the rules in [spec/03-manifest.md §3.1](../spec/03-manifest.md#31-what-the-manifest-is) that the schema can't express, that [schemas/openapi.yaml](../schemas/openapi.yaml) parses and is sound, and that the JSON examples in the spec text match the schemas.
- **Host checks** send requests to a running host and check its answers against the spec text and the component schemas in `schemas/openapi.yaml`.

It is written in Python (3.11 or later) with pytest. It can run against any host implementation that offers the test mode described below. It ships with a small stub host, used only to test the suite itself. The [reference host](../rust/README.md#test-mode) offers the test mode too, for the Core profile, and CI runs the host checks against it.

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

Start the host fresh before each run. The revocation tests end two grants, and they stay ended. The manifest update tests change two others (`manifest` and `manifest-refuse`), and the `rate-minute` grant's limit takes a minute to clear.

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

The grants have fixed roles; the first four are required:

| Role | Must have | Used for |
|---|---|---|
| `primary` | A chat capability with a bound model. Optional: the `tool_calls` and `json_output` constraints on it (tests fields inside `tools` and `response_format`), an approved chat capability with no model (tests `capability_missing`), a refused chat capability (tests `outside_grant`), an embeddings capability with a bound model (runs the embeddings checks), a vision capability with a bound model. | Most host checks. |
| `other` | A chat capability bound to a model that `primary` does not have. No embeddings capability. Best without the `tool_calls` and `json_output` constraints (tests `outside_grant` for them). | Grant boundaries: `outside_grant`, per-app grants, models and queue. |
| `revoke-self` | A chat capability with a bound model. | The app ends its own grant (`DELETE /oml/v0/grant`). |
| `revoke-user` | A chat capability with a bound model. | The user revokes the grant (the `revoke` control). |
| `jobs` (optional) | A chat capability with a bound model, and a `long-render` whose `for` names it, with `background`. A second chat capability with a bound model, and a `long-render` without `background` whose `for` names it, for the check that `options.background` is refused. Limits: small `max_queued_jobs` and `max_job_segments`, `long_jobs_window` `any_time`, `run_on_battery` `true`. | The Jobs checks ([plans/jobs.md](plans/jobs.md)). Without it they are skipped. |
| `jobs-ask` (optional) | The same as `jobs`, with `long_jobs_window` `ask`. | Asking for each job (05 §5.4). Without it those checks are skipped. |
| `jobs-idle` (optional) | A chat capability with a bound model and a `long-render` whose `for` names it. Limits: `long_jobs_window` `idle_only`, `run_on_battery` `true`. | A job waiting for the idle window (05 §5.4). |
| `jobs-window` (optional) | The same, with `long_jobs_window` one daily window. | A job waiting for a daily window (05 §5.4). |
| `jobs-battery` (optional) | The same, with `long_jobs_window` `any_time` and `run_on_battery` `false`. | Jobs held on battery power (05 §5.4). |
| `rate-minute` (optional) | A chat capability with a bound model. Limits: `requests_per_minute` from 1 to 10. | `rate_limited` for `requests_per_minute` (05 §5.4). |
| `rate-concurrent` (optional) | A chat capability with a bound model. Limits: `max_concurrent_requests` `1`. | `rate_limited` for `max_concurrent_requests` (05 §5.4). |
| `manifest` (optional) | Two chat capabilities with bound models, not named by a `long-render`. | Narrowing and widening (03 §3.4). The tests change this grant. |
| `manifest-refuse` (optional) | A chat capability with a bound model. | A refused widening (03 §3.4). The test leaves this grant unable to widen for 24 hours. |
| `wake`, `wake-ask`, `wake-off`, `wake-listen`, `wake-end` (optional) | The same as `jobs` (`wake-ask`: as `jobs-ask`), with `wake` in the manifest and `"wake": true` on the grant: the person turned the hook on. The wake server's URL is a public address literal that the host never reaches in test mode. | The wake hook (05 §5.5). Each test uses its own role, as the one-a-minute limit and ending a grant would affect the others. `wake-end` is revoked. |
| `wake-local` (optional) | The same, with a wake server at a loopback address. | A wake server at a non-public address is refused (05 §5.5). |
| `wake-name` (optional) | The same, with a wake server named `localhost`, which resolves without a network lookup. | A wake server whose name resolves to a non-public address is refused; a wake URL other than `https` is `manifest_invalid` (05 §5.5, 03 §3.7). |

To test another host, copy `fixtures/grants.json`, replace the model ids (`echo-1`, `echo-2`, `echo-embed-1`) with models your host has, and drop the `embed` capability if it has no embeddings model. The app ids are made up; they are not real keys. The suite refuses a fixture that breaks these rules, and says why.

## Test-mode controls

Some states can't be reached through the protocol: a busy queue, the user acting on the host, a job's progress, and the host's own state (power, idle time and clock, its own work). A host MAY offer these controls in test mode, under `/oml-test/v0/` on the same loopback address. They are not part of the protocol, they carry no `OML-Test-App` header, and they must not exist outside test mode. Tests that need a control the host doesn't offer are skipped, with the reason.

| Request | Effect |
|---|---|
| `GET /oml-test/v0/controls` | `200` with `{"controls": ["queue-hold", "revoke"]}`, listing the controls offered. |
| `POST /oml-test/v0/queue-hold` with `{"estimated_wait_ms": 60000, "position": 1}` | `204`. From now on, new app work waits behind simulated work until released. The host estimates the wait as `estimated_wait_ms`; `null` means it has no estimate. `position` is the position it reports. |
| `GET /oml-test/v0/queue-hold` (optional) | `200` with `{"held": 1}`: how many app requests wait behind the hold now (`0` when not held). A host that doesn't offer it answers `404` or `405`, and tests that need it skip. |
| `DELETE /oml-test/v0/queue-hold` | `204`. Release the hold; waiting work runs. |
| `POST /oml-test/v0/revoke` with `{"app_id": "<64 hex>"}` | `204`. Act as the user revoking that app's grant ([spec/01-pairing.md §1.6](../spec/01-pairing.md#16-revoking-and-ending-a-grant)). |
| `POST /oml-test/v0/job-hold` | `204`. From now on, no segment of any app's job starts until stepped or released. Listed as `job-hold`. |
| `POST /oml-test/v0/job-step` with `{"job_id": "…", "segments": 1}` | While held, run that many of the job's segments to `done`. `204` once they are, `404` for no such job. |
| `DELETE /oml-test/v0/job-hold` | `204`. Release: segments run as usual. |
| `POST /oml-test/v0/job-user` with `{"job_id": "…", "action": "pause"}` (`resume`, `cancel`) | `204`. Act as the user pausing, resuming or cancelling the job on the host (05 §5.2.3). `404` if the job can't take that action. Listed as `job-user`. |
| `POST /oml-test/v0/job-approval` with `{"job_id": "…", "choice": "now"}` (`later`, with `start_in_ms`; `refuse`) | `204`. Act as the person on the host answering an `ask` (05 §5.4). `404` if the job isn't waiting for approval. Listed as `job-approval`. |
| `POST /oml-test/v0/restart` | `204` once the host accepts requests again. Restart its job runner as after a crash, keeping what it would keep across a real restart (05 §5.2.2). Listed as `restart`. |
| `POST /oml-test/v0/job-estimate` with `{"hours": 2.5}` | `204`. From now on, the host estimates the length of each new job as that many hours, for `max_job_hours` (05 §5.4). `DELETE` returns to its own estimate. Listed as `job-estimate`. |
| `POST /oml-test/v0/job-window` with `{"open": false}` | `204`. Act as if every `idle_only` and daily window of every grant is closed now (`true`: open now): the host is not idle and its clock is outside the windows, or the reverse (05 §5.4). `DELETE` returns to the host's real idle state and clock. Listed as `job-window`. |
| `POST /oml-test/v0/power` with `{"on_battery": true}` | `204`. Act as if the host runs on battery power (`false`: on mains) (05 §5.4 `run_on_battery`). `DELETE` returns to its real power state. Listed as `power`. |
| `POST /oml-test/v0/host-busy` with `{"busy": true}` | `204`. The host is busy with its own work and pauses long jobs for it (`paused_reason` `host_busy`, 05 §5.2.2) until `false` or `DELETE`. Listed as `host-busy`. |
| `GET /oml-test/v0/wake-ups` | `200` with `{"wake_ups": [{"app_id": "…", "url": "…", "body": {…}}], "tokens_held": ["<64 hex>", …]}`: each wake-up the host would have sent since the start, with its body, in place of sending it (05 §5.5). One it refused to send has `"refused": "<reason>"` and no body. `tokens_held` lists the apps whose wake token the host still holds. Listed as `wake-ups`. `DELETE` empties the list (`204`). |
| `POST /oml-test/v0/manifest-consent` with `{"app_id": "<64 hex>", "choice": "approve"}` (`refuse`) | `204`. Act as the user answering that app's pending widening (03 §3.4). On approve, the user binds models as the host's approval screen would. `404` if nothing is pending. Listed as `manifest-consent`. |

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
| Valid and invalid manifest fixtures against `manifest.schema.json` | 03 §3.1–3.3, §3.7 |
| Rules the schema can't express: duplicate capability ids; `long-render` `for` naming a missing id or another `long-render`; a `required` capability of an unknown type; I-JSON (duplicate member names, lone surrogates, integers beyond 2^53−1) | 03 §3.1–3.2, 01 §1.3 |
| The manifest example in the spec passes every check | 03 §3.1 |
| Pairing test vectors ([fixtures/vectors/pairing.json](fixtures/vectors/pairing.json)) recomputed from their inputs: the JCS form, `manifest_digest`, the proof and the check phrase; valid offers parsed to their fields and invalid ones refused | 01 §1.2, §1.3, §1.5 |
| `openapi.yaml` parses as OpenAPI 3.1; component schemas are valid JSON Schema 2020-12; every `$ref` resolves; every operation has an `operationId` and an error response | 04 |
| Every path in `openapi.yaml` is in the method and path table | 04 §4.1 |
| Schema examples in `openapi.yaml` validate | – |
| JSON examples in the spec text match the schemas: capabilities (04 §4.2), error (04 §4.9), job request (05 §5.2.1), job (05 §5.2.2), queue (05 §5.3), wake token and wake-up (05 §5.5), client grant and pairing with a code (09 §9.4.2, §9.5) | 04, 05, 09 |
| `ErrorBody.type` lists exactly the error types of the §4.9 table | 04 §4.9 |
| The host information example in the spec matches `HostInfo` | 04 §4.3 |

### Host checks (`tests/host/`)

| Requirement | Profile | Spec | Status |
|---|---|---|---|
| `GET /oml/v0/host` matches `HostInfo`; lists `0.1` and `core` | Core | 04 §4.3, 07 §7.1 | Covered |
| `features`: each optional chat, embeddings and long-render field of 04 §4.5–4.6 and 05 §5.2.1 is accepted exactly when it is listed, and only those fields or `x-` names are listed; listed constraints are §3.3 constraints of that type or `x-` names | Core | 04 §4.3, 07 §7.2.4 | Covered if the host lists `features`; constraints by name only, and `dimensions` not sent |
| `GET /oml/v0/grant` matches `Grant` and the approved grant: capabilities, bound models, limits, `manifest_digest` = SHA-256(JCS(manifest)) | Core | 01 §1.5 | Covered |
| Each app sees its own grant and models | Core | 02 §2.6, 04 §4.2 | Covered |
| `GET /oml/v0/capabilities`: approved capabilities only, bound models, `missing` when none bound | Core | 04 §4.2 | Covered |
| `GET /v1/models`: the models bound to this grant | Core | 04 §4.2 | Covered |
| `GET /oml/v0/queue` matches `QueueState` | Core | 05 §5.3 | Covered |
| An endpoint id with no grant gets no answer | Core | 02 §2.6 | Covered (over the loopback binding) |
| `grant_revoked` after the app ends its grant | Core | 01 §1.6 | Covered |
| `grant_revoked` after the user revokes | Core | 01 §1.6 | Covered if the host offers the `revoke` control |
| A request waiting in the queue is answered `grant_revoked` when the grant ends | Core | 01 §1.6 | Covered if the host offers `queue-hold`. Without it, `test_app_ends_own_grant` still ends the grant and checks the refusals, but skips this check, as `test_user_revokes_grant` does (which also needs `revoke`). |
| `unknown_endpoint` for a path the host doesn't serve; `method_not_allowed` with an `Allow` header | Core | 04 §4.9 | Covered |
| Error bodies: shape (`ErrorResponse`, with the details each type requires), HTTP status per type, no file paths in messages | Core | 04 §4.9 | Covered for every error the suite triggers: `invalid_request`, `unknown_endpoint`, `method_not_allowed`, `unsupported_parameter`, `outside_grant`, `capability_missing`, `queue_busy`, `rate_limited`, `consent_required`, `payload_too_large`, `grant_revoked` |
| Manifest updates: narrowing applies at once (200, the capability gone, then `outside_grant`); each kind of widening is `202` with a `pending_id`, shown in `pending_manifest`, with the old grant unchanged; a new widening replaces the pending one | Core | 03 §3.4 | Covered with the `manifest` role |
| An approved widening applies, with `manifest_digest` of the approved manifest; after a refusal, a new widening is `consent_required` with `retry_after_ms` | Core | 03 §3.4, 01 §1.5 | Covered with the `manifest` and `manifest-refuse` roles and `manifest-consent` |
| `rate_limited` with `oml.limit` for `requests_per_minute` and `max_concurrent_requests` | Chat | 05 §5.4 | Covered with the `rate-minute` and `rate-concurrent` roles; the second needs `queue-hold` with its optional `GET`. Only chat requests are sent from these apps |
| Order of checks: a request that breaks two rules gets the first failing check's error | Chat | 04 §4.9 | Covered for pairs of the checks from the path to `unsupported_parameter`; the last needs `queue-hold` |
| Chat completion by capability id and by model id; supported and ignored fields accepted; all roles | Chat | 04 §4.2, §4.5 | Covered |
| `unsupported_parameter` for unknown fields and for fields named as unsupported, at every level, with `param` as the path; `null` counts as absent; the app's JSON Schemas aren't checked; `n` other than 1 | Chat | 04 §4.1, §4.5, 07 §7.2.4 | Covered; fields inside `tools` need a capability with `tool_calls` |
| Remote image URLs refused | Chat | 04 §4.5 | Covered if the fixture has a vision capability |
| An image part to a capability that is not `vision` is `outside_grant` with `oml.capability` | Chat | 04 §4.5 | Covered |
| `outside_grant`: refused capability (with `oml.capability`), model bound to another app, an unknown model, capability not in the manifest (an embeddings model of the host, asked for by `other`, whose manifest has no embeddings), JSON output or tools without their constraint | Chat | 03 §3.4, 04 §4.5 | Covered; the manifest case needs an embeddings model in `primary`, the constraint cases a bound chat capability without the constraint |
| `capability_missing` with the capability id and type; `host_link` left out rather than empty | Chat | 03 §3.6, 04 §4.2 | Covered |
| Streaming: `text/event-stream`, `data:` events matching `ChatCompletionChunk`, ends with `data: [DONE]`; `include_usage` | Chat | 04 §4.4, §4.5 | Covered |
| When the request sent `OML-Max-Wait`: `queue_busy` at once when the estimate exceeds it, or with `estimated_wait_ms` `null` when there is no estimate | Chat | 05 §5.1, 07 §7.2.5 | Covered if the host offers `queue-hold`, within the 2 s bound of 07 §7.3 |
| `null` estimate, and `null` `basis`, when the host has none | Chat | 05 §5.2.2, §5.3, 07 §7.2.6 | Covered if the host offers `queue-hold` |
| Queue shows only this app's work | Chat | 05 §5.3 | Covered if the host offers `queue-hold` |
| Queue events as SSE comments, if sent | Chat | 04 §4.4 | Covered if the host offers `queue-hold` and sends them (a MAY) |
| Embeddings: string and array input, base64, unknown field, token-array input refused | Chat | 04 §4.6 | Covered if the fixture has an embeddings capability |
| `GET /oml/v0/jobs`, `job_not_found` | Jobs | 05 §5.2.3, 04 §4.9 | Covered if the host claims Jobs |
| Creating a chat job by capability or model id; whole-job checks before `202`, with no job created; the order of checks | Jobs | 05 §5.2.1, 04 §4.9 | Covered with the `jobs` role. Over `max_job_segments`: `outside_grant` with `oml.limit`; over `max_queued_jobs`: `queue_full`; `options.background` the grant doesn't allow: `outside_grant` (05 §5.4, §5.2.1) |
| States and progress; jobs per grant | Jobs | 05 §5.2.2 | Covered with `job-hold` |
| Events: names, a segment event per finished segment, a last `state` event; closing the stream doesn't cancel | Jobs | 05 §5.2.3 | Covered with `job-hold`; each event's data is checked against `Job`, `JobSegment` or `JobProgressEvent` |
| Cancel by the app: done segments keep results, queued ones are skipped | Jobs | 05 §5.2.3 | Covered with `job-hold` |
| The user's pause, resume and cancel on the host | Jobs | 05 §5.2.3 | Covered with `job-hold` and `job-user` |
| Asking for each job: `awaiting_approval` until answered, even in the background; now runs it, later makes it `scheduled`, refuse cancels it by the user; the answer shows as a `state` event; never `awaiting_approval` without `ask` | Jobs | 05 §5.4 | Covered with the `jobs-ask` role; the answers need `job-approval`. For a later time, `estimate.start_ms` is checked to be a positive number |
| Saved segments: after a restart, a job resumes without rendering done segments again, or is `failed` with `host_restarted`; done segments keep their results | Jobs | 05 §5.2.2 | Covered with `job-hold` and `restart` |
| Results are chat completions; none before `done`, or for an unknown key: `job_not_found`; retention of at least 24 hours stated; delete | Jobs | 05 §5.2.4 | Covered with the `jobs` role |
| Over `max_job_hours` by the host's estimate: `outside_grant` with `oml.limit`; within it, accepted | Jobs | 05 §5.4 | Covered with `job-estimate` |
| A closed `idle_only` or daily window: the job is `paused`/`scheduled`, not started, and runs once the window opens; an `any_time` job isn't held | Jobs | 05 §5.2.2, §5.4 | Covered with the `jobs-idle` and `jobs-window` roles and `job-window` |
| On battery with `run_on_battery` `false`: a new job is `paused`/`on_battery`, and a job under way starts no further segment; both run on mains; a job with `run_on_battery` `true` runs on battery | Jobs | 05 §5.2.2, §5.4 | Covered with the `jobs-battery` role and `power`; the job under way needs `job-hold` |
| `paused`/`host_busy` while the host pauses long jobs for its own work | Jobs | 05 §5.2.2 | Covered with `host-busy` |
| The wake hook, optional: the token's form, `204` for `PUT` and `DELETE`, `outside_grant` without the hook (also for `options.wake`, and after the hook is turned off), `wake.token_set` in the grant; the token deleted when the hook is turned off or the grant ends; the fixed body to the manifest's URL when a job ends or waits for approval, nothing before a token is set, at most one a minute, none while the app reads the job's events, after the hook is turned off or after the grant ends; a wake server at a loopback address, or named with one, refused; a wake URL other than `https` is `manifest_invalid` | Jobs | 05 §5.5, 03 §3.4 | Covered with the `wake` roles; what is sent needs `wake-ups`. Checks that nothing was sent wait 3 seconds, so a host that delays a wake-up (allowed up to 5 minutes) passes them without showing it |
| Audio and Media | Audio, Media | 04 §4.7–4.8 | Skeletons, skipped: not yet covered |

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
| `options.background`: a job runs while no app is connected (05 §5.2.1) | Needs the real transport: over the loopback binding, "no app connected" is only the time between requests. |
| Job kinds other than `chat` (05 §5.2.1) | Belong to the Audio and Media profiles, not yet covered. |
| `paused_reason` `host_offline_resumed` (05 §5.2.2) | A host may resume an interrupted job without showing this state, so no test can require it; the stub keeps no jobs across a restart. |
| Cancelling by closing the stream (02 §2.6) | Not observable over the loopback binding. |
| ALPN: identifiers offered most preferred first; no identifier in common fails before any request (02 §2.1, 04 §4.10) | Needs the real transport. |
| The compatibility profile, optional (09) | Not yet covered; 09 §9.9 lists the checks. |

## Spec questions found

Where the spec text does not say what a host must do, the suite does not guess. It skips the check, or checks only what the text says. Questions found this way are filed as issues, and the suite follows the spec text until they are settled. These are open, found while writing the limits, window and manifest update checks, and filed as #60 to #66:

- **Short requests** (05 §5.4) (#60): which requests count toward `requests_per_minute` and `max_concurrent_requests` (model requests only, or reads such as `GET /oml/v0/queue` too), and whether the minute is sliding or fixed. The tests send only chat requests, and send enough for either kind of minute.
- **`max_job_hours`** (05 §5.4) (#61): how a host estimates a job's length before accepting it, what it does with no estimate, and whether a job that runs past the limit is stopped. The stub accepts a job it can't estimate.
- **`long_jobs_paused_reason`** (04 §4.3) (#62) is one value for the host, but `run_on_battery` is per app, so on battery one app's jobs may pause while another's run. Not tested.
- **`manifest_digest` after a narrowing** (01 §1.5) (#63): the digest is of "the manifest the user approved", and the user doesn't approve a narrowing. Not tested.
- **An unchanged manifest** (#64) is neither narrowing nor widening as 03 §3.4 is written. The stub treats it as narrowing.
- **"Everything else is widening"** (03 §3.4) (#65) makes a change to `app.version`, `app.url` or `required` need fresh consent, which may not be intended. Not tested.
- **Readings from the state table** (#66) the tests rest on: a job held by a closed window is `paused` with `scheduled` rather than `queued`; a job under way starts no further segment once the host goes on battery; a request waiting in the queue counts as in flight.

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
| `oml_conformance/offer.py` | A pairing offer parser, for the offer test vectors. |
| `oml_conformance/sse.py` | A server-sent events parser. |
| `oml_conformance/grants.py`, `grants.schema.json` | The grants fixture format. |
| `oml_conformance/controls.py` | The optional test-mode controls. |
| `fixtures/` | The grants fixture, manifest fixtures (`invalid/cases.json` says why each invalid one is invalid) and pairing test vectors (`vectors/pairing.json`). |
| `tests/static/` | Checks that need no host. |
| `tests/host/` | Checks against a running host, marked by profile. |
| `tests/test_not_covered.py` | Requirements the suite does not test, listed as skipped. |
| `plans/` | Test plans for profiles not yet covered: [Jobs](plans/jobs.md). |
| `stub_host/` | The stub host (standard library only). Not an implementation of OML. |
