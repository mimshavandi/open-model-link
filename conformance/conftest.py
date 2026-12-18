"""pytest options and shared fixtures for the OML conformance suite."""

from __future__ import annotations

from pathlib import Path

import pytest

from oml_conformance import grants as grants_mod
from oml_conformance.client import OmlClient
from oml_conformance.controls import TestControls
from oml_conformance.transport import TRANSPORTS, make_transport

HERE = Path(__file__).resolve().parent
DEFAULT_GRANTS = HERE / "fixtures" / "grants.json"


def pytest_addoption(parser: pytest.Parser) -> None:
    g = parser.getgroup("oml", "Open Model Link conformance")
    g.addoption("--host-url", help="URL of the host under test, in test mode (loopback test binding: http://127.0.0.1:PORT)")
    g.addoption(
        "--grants",
        default=str(DEFAULT_GRANTS),
        help="grants fixture the host under test was started with (default: fixtures/grants.json)",
    )
    g.addoption("--transport", default="loopback", choices=sorted(TRANSPORTS), help="how to reach the host")
    g.addoption("--controls-url", help="URL of the optional test-mode controls (default: --host-url)")
    g.addoption("--stub", action="store_true", help="start the stub host in this process and test it")


@pytest.fixture(scope="session")
def grant_fixture(pytestconfig: pytest.Config) -> grants_mod.Fixture:
    return grants_mod.load(pytestconfig.getoption("--grants"))


@pytest.fixture(scope="session")
def host_url(pytestconfig: pytest.Config) -> str:
    url = pytestconfig.getoption("--host-url")
    if pytestconfig.getoption("--stub"):
        if url:
            raise pytest.UsageError("use either --host-url or --stub, not both")
        from stub_host.server import start_in_thread

        server, _ = start_in_thread(pytestconfig.getoption("--grants"))
        pytestconfig.add_cleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_address[1]}"
    if not url:
        pytest.skip("no host under test: pass --host-url (or --stub)")
    return url


@pytest.fixture(scope="session")
def transport(pytestconfig: pytest.Config, host_url: str):
    t = make_transport(pytestconfig.getoption("--transport"), host_url)
    yield t
    t.close()


@pytest.fixture(scope="session")
def client_for(transport, grant_fixture):
    def make(role: str) -> OmlClient:
        return OmlClient(transport, grant_fixture[role].app_id)

    return make


@pytest.fixture(scope="session")
def primary(client_for) -> OmlClient:
    return client_for("primary")


@pytest.fixture(scope="session")
def other(client_for) -> OmlClient:
    return client_for("other")


@pytest.fixture(scope="session")
def host_info(primary) -> dict:
    return primary.get_ok("/oml/v0/host")


@pytest.fixture(scope="session")
def controls(pytestconfig: pytest.Config, host_url: str) -> TestControls:
    return TestControls(pytestconfig.getoption("--controls-url") or host_url)


@pytest.fixture(autouse=True)
def _profile_gate(request: pytest.FixtureRequest) -> None:
    marker = request.node.get_closest_marker("profile")
    if marker is None or marker.args[0] == "core":
        return
    profile = marker.args[0]
    info = request.getfixturevalue("host_info")
    if profile not in info.get("profiles", []):
        pytest.skip(f"host does not claim the {profile.capitalize()} profile in GET /oml/v0/host")
