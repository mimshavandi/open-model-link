"""Checks of the suite's own helpers and fixtures (no host needed)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from oml_conformance import grants, jcs, sse
from oml_conformance.controls import TestControls
from oml_conformance.transport import LoopbackTestTransport

CONFORMANCE = Path(__file__).resolve().parents[2]


def test_shipped_grants_fixture_is_usable():
    data = json.loads((CONFORMANCE / "fixtures" / "grants.json").read_text(encoding="utf-8"))
    assert grants.fixture_problems(data) == []


def test_grants_fixture_problems_are_reported():
    text = (CONFORMANCE / "fixtures" / "grants.json").read_text(encoding="utf-8")
    data = json.loads(text)
    data["grants"]["revoke-self"]["capabilities"]["nope"] = []
    problems = grants.fixture_problems(data)
    assert any("not in the manifest" in p for p in problems), problems
    data = json.loads(text)
    data["grants"]["other"]["capabilities"]["chat"] = data["grants"]["primary"]["capabilities"]["chat-main"]
    problems = grants.fixture_problems(data)
    assert any("must not be bound in primary" in p for p in problems), problems


# RFC 8785 §3.2.2.3 and appendix B number examples.
@pytest.mark.parametrize(
    "value,expected",
    [
        (0.0, "0"),
        (-0.0, "0"),
        (1.0, "1"),
        (4.5, "4.5"),
        (0.002, "0.002"),
        (1e-7, "1e-7"),
        (0.000001, "0.000001"),
        (1e21, "1e+21"),
        (1e20, "100000000000000000000"),
        (333333333.3333333, "333333333.3333333"),
        (1e23, "1e+23"),
        (5e-324, "5e-324"),
        (-1.5, "-1.5"),
        (9007199254740991, "9007199254740991"),
    ],
)
def test_jcs_numbers(value, expected):
    assert jcs.canonicalize(value) == expected


def test_jcs_sorts_keys_by_utf16_and_escapes():
    value = {"b": [1, "€\n"], "a": None, "é": True, "\U0001f600": False, "ﬁ": 1}
    assert jcs.canonicalize(value) == '{"a":null,"b":[1,"€\\n"],"é":true,"\U0001f600":false,"ﬁ":1}'


def test_sse_parser():
    lines = [b": oml-queue {\"position\":1}", b"", b"data: {\"a\":1}", b"", b"event: x", b"data: 1", b"data: 2", b"", b"data: [DONE]", b""]
    items = list(sse.parse(lines))
    assert items[0].comment == 'oml-queue {"position":1}'
    assert items[1].event.data == '{"a":1}'
    assert (items[2].event.event, items[2].event.data) == ("x", "1\n2")
    assert items[3].event.data == "[DONE]"


@pytest.mark.parametrize(
    "url",
    [
        "http://192.0.2.10:8765",
        "https://127.0.0.1:8765",
        "http://example.com:8765",
        "http://localhost:8765",
        "http://127.0.0.2:8765",
        "http://127.0.0.1",
        "http://127.0.0.1:1/x",
    ],
)
def test_loopback_binding_refuses_non_loopback(url):
    with pytest.raises(ValueError):
        LoopbackTestTransport(url)
    with pytest.raises(ValueError):
        TestControls(url)


def test_loopback_binding_accepts_loopback():
    assert LoopbackTestTransport("http://127.0.0.1:8765").authority == "127.0.0.1:8765"
    assert LoopbackTestTransport("http://[::1]:8765").authority == "[::1]:8765"
