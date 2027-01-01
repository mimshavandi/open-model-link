"""features in host information (spec/04-api.md §4.3, spec/07-conformance.md §7.2.4).

A host lists in `features` only what it accepts, and accepts what it lists
there, where the grant allows it. The request fields of chat, embeddings
and long-render jobs are checked live: each optional field the spec defines
is sent once, and the host must accept it if it lists it and refuse it with
unsupported_parameter if it doesn't. A listed field the spec doesn't define
for the type, and that isn't an x- extension, fails: it can't be checked.
Listed constraints are checked by name
only: whether a host understands one shows at pairing, which the suite
can't reach (spec/07-conformance.md §7.3).
"""

from __future__ import annotations

import re
from typing import Any

import pytest

from oml_conformance.client import assert_error
from oml_conformance.schemas import SPEC_DIR
from oml_conformance.testing import chat_body

pytestmark = pytest.mark.profile("core")

CHAT = "/v1/chat/completions"
EMB = "/v1/embeddings"
JOBS = "/oml/v0/jobs"
TOOL = {"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}

# One valid value for each optional chat field of spec/04-api.md §4.5.
CHAT_SAMPLES: dict[str, dict[str, Any]] = {
    "stream": {"stream": False},
    "stream_options": {"stream": True, "stream_options": {"include_usage": True}},
    "max_completion_tokens": {"max_completion_tokens": 8},
    "max_tokens": {"max_tokens": 8},
    "temperature": {"temperature": 0.5},
    "top_p": {"top_p": 0.9},
    "stop": {"stop": ["\n\n"]},
    "seed": {"seed": 1},
    "presence_penalty": {"presence_penalty": 0},
    "frequency_penalty": {"frequency_penalty": 0},
    "response_format": {"response_format": {"type": "text"}},
    "tools": {"tools": [TOOL]},
    "tool_choice": {"tools": [TOOL], "tool_choice": "auto"},
    "parallel_tool_calls": {"tools": [TOOL], "parallel_tool_calls": False},
    "n": {"n": 1},
}

# The same for embeddings (spec/04-api.md §4.6). `dimensions` needs the model's own
# size, which the suite can't know in advance, so it is not sent.
EMBED_SAMPLES: dict[str, dict[str, Any]] = {
    "encoding_format": {"encoding_format": "float"},
}

# The same for long-render jobs (spec/05-jobs-and-queue.md §5.2.1). `model` is left out:
# like a chat request's, it names what runs (04 §4.2) and isn't an optional part.
JOB_SAMPLES: dict[str, dict[str, Any]] = {
    "title": {"title": "Conformance"},
    "output": {"output": {"format": "text"}},
    "options": {"options": {}},
}

# The optional request fields the spec defines, per type: a host lists only these, or
# x- extensions (§4.10).
SPEC_FIELDS: dict[str, set[str]] = {
    "chat": set(CHAT_SAMPLES),
    "embeddings": set(EMBED_SAMPLES) | {"dimensions"},
    "long-render": set(JOB_SAMPLES),
}


@pytest.fixture(scope="module")
def features(host_info) -> dict[str, Any]:
    if "features" not in host_info:
        pytest.skip("the host lists no features (a SHOULD in §4.3)")
    return host_info["features"]


def _accepted(r, field: str) -> bool:
    """The host took the field: anything but unsupported_parameter naming it. A refusal
    for another reason (outside_grant for tools without tool_calls, for example) still
    means the host knows the field."""
    if r.status != 400:
        return True
    err = r.json().get("error", {})
    return not (err.get("type") == "unsupported_parameter" and err.get("param") == field)


def _spec_constraints() -> dict[str, set[str]]:
    """Constraint names per type from the tables of spec/03-manifest.md §3.3."""
    text = (SPEC_DIR / "03-manifest.md").read_text(encoding="utf-8")
    section = text.split("## 3.3 Constraints", 1)[1].split("\n## ", 1)[0]
    common = set(re.findall(r"^\| `([a-z_]+)` \|", section.split("**Per type**", 1)[0], flags=re.M))
    per_type: dict[str, set[str]] = {}
    for types, rest in re.findall(r"^\| (`[^|]+`) \| (.+) \|$", section.split("**Per type**", 1)[1], flags=re.M):
        names = set(re.findall(r"`([a-z_]+)`", rest))
        for t in re.findall(r"`([a-z-]+)`", types):
            per_type[t] = names | common
    return per_type


def test_features_name_only_known_or_extension_constraints(features):
    """§4.3: listed constraints are the §3.3 constraints of that type, or x- extensions (§4.10)."""
    known = _spec_constraints()
    for ctype, entry in features.items():
        for name in entry.get("constraints", []):
            assert name in known.get(ctype, set()) or name.startswith("x-"), (
                f"features.{ctype}.constraints lists {name!r}, which is not a {ctype} constraint of 03 §3.3"
            )


def test_features_name_only_known_or_extension_request_fields(features):
    """§4.3: a host lists only fields it accepts; a field the spec doesn't define for the
    type, and that isn't an x- extension, can't be checked and isn't one it may list."""
    for ctype, fields in SPEC_FIELDS.items():
        for name in features.get(ctype, {}).get("request_fields", []):
            assert name in fields or name.startswith("x-"), (
                f"features.{ctype}.request_fields lists {name!r}, which is not an optional {ctype} field of the spec"
            )


def test_chat_fields_listed_are_accepted_and_others_refused(features, primary, chat_cap):
    """§4.3 and §7.2.4: every optional chat field is accepted exactly when features lists it."""
    if "chat" not in features:
        pytest.skip("the host lists no chat features")
    listed = set(features["chat"].get("request_fields", []))
    for field, extra in CHAT_SAMPLES.items():
        r = primary.post(CHAT, chat_body(chat_cap, **extra))
        if field in listed:
            assert _accepted(r, field), f"features.chat lists {field!r}, but the host refused it: {r.describe()}"
        else:
            assert_error(r, "unsupported_parameter", param=field)


def test_embeddings_fields_listed_are_accepted_and_others_refused(features, primary, primary_grant):
    """§4.3 and §7.2.4: every optional embeddings field is accepted exactly when features lists it."""
    if "embeddings" not in features:
        pytest.skip("the host lists no embeddings features")
    caps = primary_grant.bound("embeddings")
    if not caps:
        pytest.skip("grants fixture has no embeddings capability with a bound model")
    listed = set(features["embeddings"].get("request_fields", []))
    for field, extra in EMBED_SAMPLES.items():
        r = primary.post(EMB, {"model": caps[0], "input": "hello", **extra})
        if field in listed:
            assert _accepted(r, field), f"features.embeddings lists {field!r}, but the host refused it: {r.describe()}"
        else:
            assert_error(r, "unsupported_parameter", param=field)


def test_long_render_fields_listed_are_accepted_and_others_refused(features, grant_fixture, client_for):
    """§4.3 and §7.2.4: every optional job field is accepted exactly when features lists it."""
    if "long-render" not in features:
        pytest.skip("the host lists no long-render features")
    if not grant_fixture.has("jobs"):
        pytest.skip("grants fixture has no `jobs` role")
    g, client = grant_fixture["jobs"], client_for("jobs")
    cap = next(
        (
            c["constraints"]["for"][0]
            for c in g.manifest["capabilities"]
            if c["type"] == "long-render" and c["id"] in g.capabilities
        ),
        None,
    )
    if cap is None:
        pytest.skip("the `jobs` role has no long-render capability")
    listed = set(features["long-render"].get("request_fields", []))
    segments = [{"key": "p", "input": {"messages": [{"role": "user", "content": "Part."}]}}]
    for field, extra in JOB_SAMPLES.items():
        r = client.post(JOBS, {"capability": cap, "kind": "chat", "segments": segments, **extra})
        if r.status == 202:
            client.call("DELETE", f"{JOBS}/{r.json()['id']}")
        if field in listed:
            assert _accepted(r, field), f"features.long-render lists {field!r}, but the host refused it: {r.describe()}"
        else:
            assert_error(r, "unsupported_parameter", param=field)
