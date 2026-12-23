"""The order of checks (spec/04-api.md §4.9): a request that breaks more than one
rule gets the error of the first check that fails. Each test breaks two rules."""

from __future__ import annotations

import pytest

from oml_conformance.client import assert_error
from oml_conformance.testing import chat_body

pytestmark = pytest.mark.profile("chat")

CHAT = "/v1/chat/completions"
UNKNOWN = {"oml_conformance_unknown_field": 1}


@pytest.fixture
def foreign_model(other_grant) -> str:
    """A model the host has, bound only to the `other` app."""
    return other_grant.capabilities[other_grant.bound("chat")[0]][0]


@pytest.fixture
def unbound_chat(primary_grant) -> str:
    unbound = primary_grant.unbound("chat")
    if not unbound:
        pytest.skip("grants fixture has no approved chat capability without a model")
    return unbound[0]


def test_unknown_endpoint_before_payload_too_large(primary, host_info):
    limit = host_info["max_request_bytes"]
    if limit > 8 * 1024 * 1024:
        pytest.skip(f"host limit is {limit} bytes; the suite sends at most 8 MiB")
    r = primary.post(
        "/v1/oml-conformance-no-such-path",
        body=b"x" * (limit + 1),
        headers={"Content-Type": "application/json"},
        timeout=30,
    )
    assert_error(r, "unknown_endpoint")


def test_payload_too_large_before_invalid_request(primary, host_info):
    limit = host_info["max_request_bytes"]
    if limit > 8 * 1024 * 1024:
        pytest.skip(f"host limit is {limit} bytes; the suite sends at most 8 MiB")
    r = primary.post(CHAT, body=b"x" * (limit + 1), headers={"Content-Type": "application/json"}, timeout=30)
    assert_error(r, "payload_too_large")


def test_invalid_request_before_outside_grant(primary, foreign_model):
    assert_error(primary.post(CHAT, {"model": foreign_model}), "invalid_request")


def test_invalid_request_before_unsupported_parameter(primary, chat_cap):
    assert_error(primary.post(CHAT, {"model": chat_cap, **UNKNOWN}), "invalid_request")


def test_outside_grant_before_unsupported_parameter(primary, foreign_model):
    assert_error(primary.post(CHAT, chat_body(foreign_model, **UNKNOWN)), "outside_grant")


def test_outside_grant_before_capability_missing(primary, primary_grant, unbound_chat):
    """A grant constraint (outside_grant) is checked before a missing model."""
    if primary_grant.manifest_capability(unbound_chat).get("constraints", {}).get("json_output"):
        pytest.skip(f"{unbound_chat} has the json_output constraint")
    r = primary.post(CHAT, chat_body(unbound_chat, response_format={"type": "json_object"}))
    assert_error(r, "outside_grant", param="response_format")


def test_capability_missing_before_unsupported_parameter(primary, unbound_chat):
    assert_error(primary.post(CHAT, chat_body(unbound_chat, **UNKNOWN)), "capability_missing")


def test_unsupported_parameter_before_queue_busy(primary, chat_cap, held_queue):
    held_queue(60000)
    r = primary.post(CHAT, chat_body(chat_cap, **UNKNOWN), headers={"OML-Max-Wait": "1000"}, timeout=10)
    assert_error(r, "unsupported_parameter")


def test_image_part_outside_grant_before_unsupported_parameter(primary, chat_cap):
    """An image part to a chat capability (outside_grant, §4.5) with an unknown field."""
    messages = [
        {
            "role": "user",
            "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}],
        }
    ]
    assert_error(primary.post(CHAT, {"model": chat_cap, "messages": messages, **UNKNOWN}), "outside_grant")
