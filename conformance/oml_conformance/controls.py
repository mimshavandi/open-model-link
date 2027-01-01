"""Optional test-mode controls of the host under test.

Some states can't be reached through the protocol alone: a busy queue, or
the user revoking a grant on the host. A host MAY offer these controls in
test mode under `/oml-test/v0/` on the same loopback address. They are not
part of the protocol. Tests that need a control the host doesn't offer are
skipped with the reason. See conformance/README.md, "Test-mode controls".
"""

from __future__ import annotations

import http.client
import json
from typing import Any

from .loopback import parse_loopback_url

PREFIX = "/oml-test/v0"
QUEUE_HOLD = "queue-hold"
REVOKE = "revoke"
JOB_HOLD = "job-hold"
JOB_USER = "job-user"
JOB_APPROVAL = "job-approval"
RESTART = "restart"
JOB_ESTIMATE = "job-estimate"
JOB_WINDOW = "job-window"
POWER = "power"
HOST_BUSY = "host-busy"
MANIFEST_CONSENT = "manifest-consent"
WAKE_UPS = "wake-ups"


class TestControls:
    __test__ = False  # not a pytest test class

    def __init__(self, base_url: str, timeout: float = 10.0):
        self.hostname, self.port = parse_loopback_url(base_url, "test-mode controls")
        self.timeout = timeout
        self._offered: set[str] | None = None

    def _call(self, method: str, path: str, body: Any = None) -> tuple[int, bytes]:
        conn = http.client.HTTPConnection(self.hostname, self.port, timeout=self.timeout)
        try:
            data = json.dumps(body).encode() if body is not None else b""
            headers = {"Connection": "close"}
            if body is not None:
                headers["Content-Type"] = "application/json"
            if body is not None or method in ("POST", "DELETE"):
                headers["Content-Length"] = str(len(data))
            conn.request(method, PREFIX + path, body=data or None, headers=headers)
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def offered(self) -> set[str]:
        if self._offered is None:
            try:
                status, body = self._call("GET", "/controls")
                self._offered = set(json.loads(body)["controls"]) if status == 200 else set()
            except (OSError, ValueError, KeyError, http.client.HTTPException):
                self._offered = set()
        return self._offered

    def offers(self, control: str) -> bool:
        return control in self.offered()

    def hold_queue(self, estimated_wait_ms: int | None, position: int = 1) -> None:
        """Make the host queue new app work behind simulated work until released.

        `estimated_wait_ms` is the wait the host should estimate; None means
        the host has no estimate.
        """
        status, body = self._call(
            "POST", "/queue-hold", {"estimated_wait_ms": estimated_wait_ms, "position": position}
        )
        assert status == 204, f"queue-hold control failed: HTTP {status} {body[:200]!r}"

    def held_requests(self) -> int | None:
        """How many app requests wait behind the hold, or None if the host
        doesn't report it (GET on the queue-hold control is optional)."""
        status, body = self._call("GET", "/queue-hold")
        if status != 200:
            return None
        held = json.loads(body).get("held")
        assert isinstance(held, int) and not isinstance(held, bool), f"queue-hold GET must give an integer `held`, got {body[:200]!r}"
        return held

    def release_queue(self) -> None:
        status, body = self._call("DELETE", "/queue-hold")
        assert status == 204, f"queue-hold release failed: HTTP {status} {body[:200]!r}"

    def revoke(self, app_id: str) -> None:
        """Act as the user revoking the app's grant on the host (spec/01-pairing.md §1.6)."""
        status, body = self._call("POST", "/revoke", {"app_id": app_id})
        assert status == 204, f"revoke control failed: HTTP {status} {body[:200]!r}"

    def hold_jobs(self) -> None:
        """Stop every job's segments from starting until stepped or released."""
        status, body = self._call("POST", "/job-hold", {})
        assert status == 204, f"job-hold control failed: HTTP {status} {body[:200]!r}"

    def step_job(self, job_id: str, segments: int = 1) -> None:
        """While held, let that many of the job's segments run to done."""
        status, body = self._call("POST", "/job-step", {"job_id": job_id, "segments": segments})
        assert status == 204, f"job-step control failed: HTTP {status} {body[:200]!r}"

    def release_jobs(self) -> None:
        status, body = self._call("DELETE", "/job-hold")
        assert status == 204, f"job-hold release failed: HTTP {status} {body[:200]!r}"

    def wake_ups(self, app_id: str) -> list[dict[str, Any]]:
        """The wake-ups the host would have sent for that app, or refused (05 §5.5)."""
        status, body = self._call("GET", "/wake-ups")
        assert status == 200, f"wake-ups control failed: HTTP {status} {body[:200]!r}"
        return [w for w in json.loads(body)["wake_ups"] if w.get("app_id") == app_id]

    def tokens_held(self) -> set[str] | None:
        """The app ids whose wake token the host still holds (05 §5.5), or None if the
        host's wake-ups control doesn't list them."""
        status, body = self._call("GET", "/wake-ups")
        assert status == 200, f"wake-ups control failed: HTTP {status} {body[:200]!r}"
        held = json.loads(body).get("tokens_held")
        return None if held is None else set(held)

    def clear_wake_ups(self) -> None:
        status, body = self._call("DELETE", "/wake-ups")
        assert status == 204, f"wake-ups clear failed: HTTP {status} {body[:200]!r}"

    def user_job(self, job_id: str, action: str) -> None:
        """Act as the user pausing, resuming or cancelling a job on the host."""
        status, body = self._call("POST", "/job-user", {"job_id": job_id, "action": action})
        assert status == 204, f"job-user control ({action}) failed: HTTP {status} {body[:200]!r}"

    def approve_job(self, job_id: str, choice: str, start_in_ms: int | None = None) -> None:
        """Act as the person answering an `ask`: now, later or refuse (05 §5.4)."""
        req: dict = {"job_id": job_id, "choice": choice}
        if start_in_ms is not None:
            req["start_in_ms"] = start_in_ms
        status, body = self._call("POST", "/job-approval", req)
        assert status == 204, f"job-approval control ({choice}) failed: HTTP {status} {body[:200]!r}"

    def restart(self) -> None:
        """Restart the host's job runner as after a crash; returns once it accepts requests."""
        status, body = self._call("POST", "/restart", {})
        assert status == 204, f"restart control failed: HTTP {status} {body[:200]!r}"

    def _set(self, control: str, body: dict | None) -> None:
        """POST a host condition, or DELETE it (body None) to return to the host's own state."""
        status, resp = self._call("POST" if body is not None else "DELETE", f"/{control}", body)
        assert status == 204, f"{control} control failed: HTTP {status} {resp[:200]!r}"

    def set_job_estimate(self, hours: float | None) -> None:
        """The host estimates each new job's length as `hours`; None: its own estimate again."""
        self._set(JOB_ESTIMATE, None if hours is None else {"hours": hours})

    def set_job_window(self, open_now: bool | None) -> None:
        """Every idle_only and daily window is open (or closed) now; None: the host's own state."""
        self._set(JOB_WINDOW, None if open_now is None else {"open": open_now})

    def set_power(self, on_battery: bool | None) -> None:
        """The host runs on battery power (or mains); None: its real power state."""
        self._set(POWER, None if on_battery is None else {"on_battery": on_battery})

    def set_host_busy(self, busy: bool | None) -> None:
        """The host is busy with its own work and pauses long jobs for it; None: its own state."""
        self._set(HOST_BUSY, None if busy is None else {"busy": busy})

    def answer_manifest(self, app_id: str, choice: str) -> None:
        """Act as the user approving or refusing the app's pending widening (03 §3.4)."""
        status, body = self._call("POST", "/manifest-consent", {"app_id": app_id, "choice": choice})
        assert status == 204, f"manifest-consent control ({choice}) failed: HTTP {status} {body[:200]!r}"
