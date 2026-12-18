"""Chat profile, optional part: POST /v1/embeddings (spec/04-api.md §4.6).

Runs only if the primary grant in the fixture has an embeddings capability
with a bound model, and the host lists it in GET /oml/v0/capabilities.
"""

from __future__ import annotations

import base64
import binascii

import pytest

from oml_conformance.client import assert_error, assert_json_content_type
from oml_conformance.schemas import assert_valid_response

pytestmark = pytest.mark.profile("chat")

EMB = "/v1/embeddings"


@pytest.fixture(scope="module")
def embed(primary, primary_grant) -> tuple[str, list[str]]:
    caps = primary_grant.bound("embeddings")
    if not caps:
        pytest.skip("grants fixture has no embeddings capability with a bound model (host claims none)")
    listed = {c["id"]: c for c in primary.get_ok("/oml/v0/capabilities")["capabilities"]}
    assert caps[0] in listed, f"the grant has embeddings capability {caps[0]!r} but GET /oml/v0/capabilities omits it"
    return caps[0], primary_grant.capabilities[caps[0]]


def _ok(r, models: list[str], count: int) -> dict:
    assert r.status == 200, f"expected 200, got {r.describe()}"
    assert_json_content_type(r)
    data = r.json()
    assert_valid_response(EMB, "post", "200", data)
    assert data["model"] in models, f"model must be one of the bound models {models}"
    assert [d["index"] for d in data["data"]] == list(range(count)), "one embedding per input, in order"
    return data


def test_single_input(primary, embed):
    cap, models = embed
    data = _ok(primary.post(EMB, {"model": cap, "input": "hello world"}), models, 1)
    vec = data["data"][0]["embedding"]
    assert isinstance(vec, list) and vec and all(isinstance(x, (int, float)) for x in vec)


def test_array_input_by_model_id(primary, embed):
    _, models = embed
    data = _ok(primary.post(EMB, {"model": models[0], "input": ["one", "two"]}), models, 2)
    a, b = (d["embedding"] for d in data["data"])
    assert len(a) == len(b), "embeddings from one model have one size"


def test_base64_encoding(primary, embed):
    cap, models = embed
    data = _ok(primary.post(EMB, {"model": cap, "input": "hello", "encoding_format": "base64"}), models, 1)
    emb = data["data"][0]["embedding"]
    assert isinstance(emb, str), "encoding_format base64 returns a string"
    try:
        base64.b64decode(emb, validate=True)
    except binascii.Error as exc:
        raise AssertionError(f"embedding is not valid base64: {exc}") from None


def test_unknown_field_is_refused(primary, embed):
    """§4.1 and §7.2.4."""
    cap, _ = embed
    field = "oml_conformance_unknown_field"
    assert_error(primary.post(EMB, {"model": cap, "input": "x", field: True}), "unsupported_parameter", param=field)


def test_token_array_input_is_refused(primary, embed):
    """§4.6: token-array input is unsupported_parameter."""
    cap, _ = embed
    assert_error(primary.post(EMB, {"model": cap, "input": [[1, 2, 3]]}), "unsupported_parameter", param="input")
