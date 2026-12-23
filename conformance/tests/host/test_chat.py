"""Chat profile: POST /v1/chat/completions (spec/04-api.md §4.4, §4.5), the grant
checks of spec/03-manifest.md §3.4, and the error shape of §4.9."""

from __future__ import annotations

import json

import pytest

from oml_conformance import sse
from oml_conformance.client import assert_error, assert_json_content_type
from oml_conformance.schemas import assert_valid_component, assert_valid_response
from oml_conformance.testing import chat_body

pytestmark = pytest.mark.profile("chat")

CHAT = "/v1/chat/completions"
UNKNOWN = "oml_conformance_unknown_field"
TOOL = {"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}


def _chat_capability(grant_fixture, constraint: str, has: bool) -> tuple[str, str]:
    """(grant role, chat capability id with a bound model) whose `constraint` is on (has) or off."""
    for role in ("primary", "other"):
        g = grant_fixture[role]
        for cap in g.bound("chat"):
            if bool(g.manifest_capability(cap).get("constraints", {}).get(constraint)) == has:
                return role, cap
    pytest.skip(f"grants fixture has no bound chat capability {'with' if has else 'without'} {constraint}")


def _completion(r, models: list[str]) -> dict:
    assert r.status == 200, f"expected 200, got {r.describe()}"
    assert_json_content_type(r)
    data = r.json()
    assert_valid_response(CHAT, "post", "200", data)
    assert len(data["choices"]) == 1, "only n = 1 is supported, so there is one choice"
    msg = data["choices"][0]["message"]
    assert msg["role"] == "assistant"
    assert isinstance(msg.get("content"), str)
    usage = data.get("usage")
    assert isinstance(usage, dict), "§4.5: the response carries usage counts"
    for key in ("prompt_tokens", "completion_tokens", "total_tokens"):
        assert isinstance(usage.get(key), int), f"usage.{key} must be an integer"
    assert data["model"] in models, f"§4.5: model must be the model id that ran, one of {models}"
    return data


# --- completions --------------------------------------------------------------


def test_completion_by_capability_id(primary, chat_cap, chat_models):
    """§4.2: `model` may be a capability id; the host picks a bound model."""
    _completion(primary.post(CHAT, chat_body(chat_cap)), chat_models)


def test_completion_by_model_id(primary, chat_models):
    data = _completion(primary.post(CHAT, chat_body(chat_models[0])), chat_models)
    assert data["model"] == chat_models[0]


def test_supported_fields_are_accepted(primary, chat_cap, chat_models):
    """§4.5: fields listed as supported are not refused."""
    body = chat_body(
        chat_cap,
        stream=False,
        max_completion_tokens=16,
        temperature=0.2,
        top_p=0.9,
        stop=["\n\n"],
        seed=7,
        n=1,
    )
    _completion(primary.post(CHAT, body, headers={"OML-Priority": "interactive"}), chat_models)


def test_older_max_tokens_is_accepted(primary, chat_cap, chat_models):
    _completion(primary.post(CHAT, chat_body(chat_cap, max_tokens=16)), chat_models)


def test_ignored_fields_are_accepted(primary, chat_cap, chat_models):
    """§4.5: `user`, `metadata` and `store` are listed as ignored, so they are not refused."""
    body = chat_body(chat_cap, user="someone", metadata={"k": "v"}, store=True)
    _completion(primary.post(CHAT, body), chat_models)


def test_all_roles_are_accepted(primary, chat_cap, chat_models):
    """§4.5: roles system, developer, user, assistant (and tool)."""
    body = {
        "model": chat_cap,
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "developer", "content": "Answer in English."},
            {"role": "user", "content": "Hi."},
            {"role": "assistant", "content": "Hello."},
            {"role": "user", "content": [{"type": "text", "text": "Say it again."}]},
        ],
    }
    _completion(primary.post(CHAT, body), chat_models)


# --- unsupported_parameter (§4.1, §7.2.4) -------------------------------------


def test_unknown_field_is_refused(primary, chat_cap):
    """§4.1 and §7.2.4: an unknown request field gives unsupported_parameter, not silence."""
    field = "oml_conformance_unknown_field"
    r = primary.post(CHAT, chat_body(chat_cap, **{field: 1}))
    assert_error(r, "unsupported_parameter", param=field)


def test_null_fields_count_as_absent(primary, chat_cap, chat_models):
    """§4.1: a field whose value is null is treated as absent, at every level, so a
    client can send back a message as it kept it."""
    body = {
        "model": chat_cap,
        "messages": [
            {"role": "user", "content": "Hi.", "name": None},
            {"role": "assistant", "content": "Hello.", "refusal": None},
            {"role": "user", "content": [{"type": "text", "text": "Again.", UNKNOWN: None}]},
        ],
        "stream": None,
        UNKNOWN: None,
    }
    _completion(primary.post(CHAT, body), chat_models)


@pytest.mark.parametrize(
    "where",
    ["messages[0]", "messages[0].content[0]", "stream_options", "response_format"],
)
def test_nested_unknown_field_is_refused(primary, chat_cap, where):
    """§4.1: no silent ignoring applies inside the objects the spec defines, and
    `param` gives the field's path."""
    body = chat_body(chat_cap, stream=True, stream_options={"include_usage": True}, response_format={"type": "text"})
    body["messages"][0]["content"] = [{"type": "text", "text": "Say hello."}]
    target = {
        "messages[0]": body["messages"][0],
        "messages[0].content[0]": body["messages"][0]["content"][0],
        "stream_options": body["stream_options"],
        "response_format": body["response_format"],
    }[where]
    target[UNKNOWN] = 1
    assert_error(primary.post(CHAT, body), "unsupported_parameter", param=f"{where}.{UNKNOWN}")


@pytest.mark.parametrize("where", ["tools[0]", "tools[0].function"])
def test_unknown_field_in_a_tool_is_refused(client_for, grant_fixture, where):
    """§4.1: also inside the items of `tools`."""
    role, cap = _chat_capability(grant_fixture, "tool_calls", True)
    tool = json.loads(json.dumps(TOOL))
    (tool if where == "tools[0]" else tool["function"])[UNKNOWN] = 1
    r = client_for(role).post(CHAT, chat_body(cap, tools=[tool]))
    assert_error(r, "unsupported_parameter", param=f"{where}.{UNKNOWN}")


def test_app_json_is_not_checked_for_unknown_fields(client_for, grant_fixture):
    """§4.1: the JSON Schemas in tools[].function.parameters and
    response_format.json_schema are the app's data, not request fields."""
    role, cap = _chat_capability(grant_fixture, "tool_calls", True)
    g = grant_fixture[role]
    if not g.manifest_capability(cap).get("constraints", {}).get("json_output"):
        pytest.skip(f"{cap} has tool_calls but not json_output")
    schema = {"type": "object", "x-oml-conformance": {"anything": 1}}
    tool = {"type": "function", "function": {"name": "lookup", "parameters": schema}}
    rf = {"type": "json_schema", "json_schema": {"name": "answer", "schema": schema}}
    _completion(client_for(role).post(CHAT, chat_body(cap, tools=[tool], response_format=rf)), g.capabilities[cap])


def test_n_other_than_one_is_unsupported_parameter(primary, chat_cap):
    """§4.5: `n` is only 1; another value is unsupported_parameter."""
    assert_error(primary.post(CHAT, chat_body(chat_cap, n=2)), "unsupported_parameter", param="n")


@pytest.mark.parametrize(
    "field,value",
    [
        ("logprobs", True),
        ("audio", {"voice": "alloy", "format": "wav"}),
        ("modalities", ["text", "audio"]),
        ("web_search_options", {}),
    ],
)
def test_listed_unsupported_fields_are_refused(primary, chat_cap, field, value):
    """§4.5: fields named as examples of "anything else" give unsupported_parameter."""
    r = primary.post(CHAT, chat_body(chat_cap, **{field: value}))
    assert_error(r, "unsupported_parameter", param=field)


def test_remote_image_url_is_refused(primary, primary_grant):
    """§4.5: remote image URLs are refused with unsupported_parameter."""
    vision = primary_grant.bound("vision")
    if not vision:
        pytest.skip("grants fixture has no vision capability with a bound model")
    body = {
        "model": vision[0],
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "What is this?"},
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}},
                ],
            }
        ],
    }
    assert_error(primary.post(CHAT, body), "unsupported_parameter")


def _image_message() -> list[dict]:
    return [
        {
            "role": "user",
            "content": [
                {"type": "text", "text": "What is this?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
            ],
        }
    ]


def test_image_part_to_chat_is_outside_grant(primary, chat_cap):
    """§4.5: an image_url part sent to a capability that is not vision is
    outside_grant, with oml.capability naming the capability."""
    err = assert_error(primary.post(CHAT, {"model": chat_cap, "messages": _image_message()}), "outside_grant")
    cap = (err.get("oml") or {}).get("capability") or {}
    assert cap.get("id") == chat_cap, f"oml.capability must name {chat_cap!r}, got {cap!r}"


# --- invalid_request (§4.9) ---------------------------------------------------


def test_malformed_json_is_invalid_request(primary):
    r = primary.post(CHAT, body=b'{"model": "x", "messages": [', headers={"Content-Type": "application/json"})
    assert_error(r, "invalid_request")


def test_missing_messages_is_invalid_request(primary, chat_cap):
    assert_error(primary.post(CHAT, {"model": chat_cap}), "invalid_request")


def test_payload_too_large(primary, host_info, chat_cap):
    """§4.9 payload_too_large, against the host's stated max_request_bytes (§4.3)."""
    limit = host_info["max_request_bytes"]
    if limit > 8 * 1024 * 1024:
        pytest.skip(f"host limit is {limit} bytes; the suite sends at most 8 MiB")
    body = json.dumps(chat_body(chat_cap, "x" * (limit + 1))).encode()
    r = primary.post(CHAT, body=body, headers={"Content-Type": "application/json"}, timeout=30)
    err = assert_error(r, "payload_too_large")
    if "max_bytes" in err.get("oml", {}):
        assert err["oml"]["max_bytes"] == limit, "oml.max_bytes should match GET /oml/v0/host max_request_bytes"


# --- grant checks (spec/03-manifest.md §3.4, §3.6) ---------------------------


def test_refused_capability_is_outside_grant(primary, primary_grant):
    """§3.4: a capability the user refused is not in the grant: outside_grant."""
    refused = primary_grant.refused("chat")
    if not refused:
        pytest.skip("grants fixture has no refused chat capability in the primary grant")
    err = assert_error(primary.post(CHAT, chat_body(refused[0])), "outside_grant")
    cap = err.get("oml", {}).get("capability")
    assert cap is not None and cap.get("id") == refused[0], (
        f"§4.9: outside_grant for one capability carries oml.capability, got {cap!r}"
    )


def test_unknown_model_is_outside_grant(primary):
    """§3.4: a `model` that is neither a model bound to the grant nor a capability
    id of the manifest is outside_grant, whether or not the host has it."""
    assert_error(primary.post(CHAT, chat_body("oml-conformance-no-such-model")), "outside_grant")


@pytest.mark.parametrize(
    "constraint,field,value",
    [
        ("json_output", "response_format", {"type": "json_object"}),
        ("json_output", "response_format", {"type": "json_schema", "json_schema": {"name": "a", "schema": {}}}),
        ("tool_calls", "tools", [TOOL]),
    ],
)
def test_missing_constraint_is_outside_grant(client_for, grant_fixture, constraint, field, value):
    """§4.5: JSON output needs json_output, and tools need tool_calls; without
    them the request is outside_grant, and `param` names the field."""
    role, cap = _chat_capability(grant_fixture, constraint, False)
    r = client_for(role).post(CHAT, chat_body(cap, **{field: value}))
    assert_error(r, "outside_grant", param=field)


def test_model_not_bound_to_this_app_is_outside_grant(primary, other_grant):
    """§3.4: a model id not bound to the capability gives outside_grant, even if
    the host has that model and another app may use it."""
    model = other_grant.capabilities[other_grant.bound("chat")[0]][0]
    assert_error(primary.post(CHAT, chat_body(model)), "outside_grant")


def test_capability_not_in_manifest_is_outside_grant(other, primary_grant):
    """§3.4: the app can never use anything outside its manifest. The `other`
    app never asked for embeddings, so an embeddings request naming a real
    embeddings model of the host (bound only in the primary grant) is
    outside_grant: the capability is not in its grant and the model is not
    bound to it."""
    embed = primary_grant.bound("embeddings")
    if not embed:
        pytest.skip("grants fixture has no embeddings model in the primary grant to ask for from `other`")
    model = primary_grant.capabilities[embed[0]][0]
    r = other.post("/v1/embeddings", {"model": model, "input": "hello"})
    assert_error(r, "outside_grant")


def test_unbound_capability_is_capability_missing(primary, primary_grant):
    """§3.6: a capability in the grant with no bound model gives capability_missing,
    carrying the capability type and manifest id."""
    unbound = primary_grant.unbound("chat")
    if not unbound:
        pytest.skip("grants fixture has no approved chat capability without a model")
    err = assert_error(primary.post(CHAT, chat_body(unbound[0])), "capability_missing")
    cap = err.get("oml", {}).get("capability")
    assert cap == {"id": unbound[0], "type": "chat"}, f"§3.6: oml.capability must carry id and type, got {cap!r}"
    if "host_link" in err["oml"]:
        link = err["oml"]["host_link"]
        assert isinstance(link, str) and link, f"§4.2: a host with no link leaves host_link out, got {link!r}"


# --- streaming (§4.4) ---------------------------------------------------------


def _stream(client, body: dict, headers: dict | None = None) -> tuple[list[dict], list[str]]:
    """Send a streamed request; return (chunk objects, comment lines)."""
    resp = client.open("POST", CHAT, body, headers=headers, timeout=30)
    try:
        assert resp.status == 200, f"expected 200, got HTTP {resp.status}: {resp.read()[:300]!r}"
        ctype = (resp.header("content-type") or "").split(";")[0].strip().lower()
        assert ctype == "text/event-stream", f"§4.4: streamed responses are text/event-stream, got {ctype!r}"
        chunks: list[dict] = []
        comments: list[str] = []
        done = False
        for item in sse.parse(resp.iter_lines()):
            if item.comment is not None:
                comments.append(item.comment)
                continue
            ev = item.event
            assert ev.event != "__unterminated__", "the stream ended in the middle of an event"
            assert not done, "§4.4: nothing may follow data: [DONE]"
            if ev.data == "[DONE]":
                done = True
                continue
            chunks.append(json.loads(ev.data))
        assert done, "§4.4: the stream must end with data: [DONE]"
        return chunks, comments
    finally:
        resp.close()


def _check_chunks(chunks: list[dict], models: list[str]) -> None:
    """§4.5: each event is a `ChatCompletionChunk` (openapi.yaml). The suite does
    not require OpenAI behaviour that 04 §4.4 and §4.5 don't state, such as one
    `id` shared by all chunks of a completion."""
    assert chunks, "no chat.completion.chunk events before [DONE]"
    finish = []
    for c in chunks:
        assert_valid_component("ChatCompletionChunk", c)
        assert c["model"] in models, f"chunk model must be the model id that ran, one of {models}"
        for choice in c["choices"]:
            assert choice["index"] == 0
            if choice["finish_reason"] is not None:
                finish.append(choice["finish_reason"])
    assert finish and finish[-1] in ("stop", "length", "tool_calls", "content_filter"), "no finish_reason was sent"


def test_streaming(primary, chat_cap, chat_models):
    chunks, _ = _stream(primary, chat_body(chat_cap, stream=True))
    _check_chunks(chunks, chat_models)


def test_streaming_with_usage(primary, chat_cap, chat_models):
    """§4.5: stream_options.include_usage is supported."""
    chunks, _ = _stream(primary, chat_body(chat_cap, stream=True, stream_options={"include_usage": True}))
    _check_chunks(chunks, chat_models)
    usage = [c["usage"] for c in chunks if c.get("usage")]
    assert usage, "include_usage was asked for, but no chunk carried usage"
    for key in ("prompt_tokens", "completion_tokens", "total_tokens"):
        assert isinstance(usage[-1].get(key), int), f"usage.{key} must be an integer"

