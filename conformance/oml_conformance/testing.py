"""Small helpers shared by the host checks."""

from __future__ import annotations

import threading
import time
from collections.abc import Callable
from typing import Any

from .client import OmlClient, Result


def chat_body(model: str, text: str = "Say hello.", **extra: Any) -> dict[str, Any]:
    return {"model": model, "messages": [{"role": "user", "content": text}], **extra}


class Background:
    """Runs one call in a thread and keeps its result or exception."""

    def __init__(self, fn: Callable[[], Any]):
        self.result: Any = None
        self.error: BaseException | None = None
        self._thread = threading.Thread(target=self._run, args=(fn,), daemon=True)
        self._thread.start()

    def _run(self, fn: Callable[[], Any]) -> None:
        try:
            self.result = fn()
        except BaseException as exc:  # noqa: BLE001 - reported to the test
            self.error = exc

    def join(self, timeout: float) -> bool:
        self._thread.join(timeout)
        return not self._thread.is_alive()


def wait_for_queue_item(client: OmlClient, timeout: float = 5.0) -> dict[str, Any] | None:
    """Poll GET /oml/v0/queue until one of this app's requests shows up."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        data = client.get_ok("/oml/v0/queue")
        for item in data["items"]:
            if item["kind"] == "request":
                return item
        time.sleep(0.1)
    return None


def ok_json(r: Result, what: str) -> Any:
    assert r.status == 200, f"{what}: expected 200, got {r.describe()}"
    return r.json()
