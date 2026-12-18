"""Safety of the loopback test binding itself. NOT protocol checks.

A host's test mode must not let other local processes or web pages act as an
app. These rules come from conformance/README.md ("The loopback test
binding"), modelled on the loopback proxy rules of spec/02-transport.md §2.7.
"""

from __future__ import annotations

import pytest

from oml_conformance.transport import LoopbackTestTransport, NoResponse, Request


@pytest.fixture
def loopback(transport) -> LoopbackTestTransport:
    if not isinstance(transport, LoopbackTestTransport):
        pytest.skip("only for the loopback test binding")
    return transport


def test_request_without_app_header_gets_no_answer(loopback):
    with pytest.raises(NoResponse):
        loopback.open(None, Request("GET", "/oml/v0/host"), timeout=10).read()


def test_browser_origin_gets_no_answer(loopback, grant_fixture):
    req = Request("GET", "/oml/v0/host", headers={"Origin": "http://example.com"})
    with pytest.raises(NoResponse):
        loopback.open(grant_fixture["primary"].app_id, req, timeout=10).read()


def test_non_loopback_host_header_gets_no_answer(loopback, grant_fixture):
    """Against DNS rebinding: Host must be the loopback address and port."""
    with pytest.raises(NoResponse):
        loopback.open_raw(
            Request("GET", "/oml/v0/host"),
            app_id=grant_fixture["primary"].app_id,
            timeout=10,
            host_header=f"example.com:{loopback.port}",
        ).read()
