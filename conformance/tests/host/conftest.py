"""Fixtures for host checks. Every test here needs a running host."""

from __future__ import annotations

import pytest

from oml_conformance.controls import QUEUE_HOLD, TestControls
from oml_conformance.grants import GrantFixture


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    for item in items:
        if "tests/host/" in item.nodeid.replace("\\", "/"):
            item.add_marker(pytest.mark.host)


@pytest.fixture(scope="session")
def primary_grant(grant_fixture) -> GrantFixture:
    return grant_fixture["primary"]


@pytest.fixture(scope="session")
def other_grant(grant_fixture) -> GrantFixture:
    return grant_fixture["other"]


@pytest.fixture(scope="session")
def chat_cap(primary_grant) -> str:
    """A chat capability id in the primary grant with a bound model."""
    return primary_grant.bound("chat")[0]


@pytest.fixture(scope="session")
def chat_models(primary_grant, chat_cap) -> list[str]:
    return primary_grant.capabilities[chat_cap]


@pytest.fixture
def held_queue(controls: TestControls):
    """Hold the host's queue through the queue-hold control, and always release it."""
    if not controls.offers(QUEUE_HOLD):
        pytest.skip("host offers no queue-hold test-mode control, so a busy queue can't be set up")
    held = []

    def hold(estimated_wait_ms: int | None, position: int = 1) -> None:
        controls.hold_queue(estimated_wait_ms, position)
        held.append(True)

    yield hold
    if held:
        controls.release_queue()
