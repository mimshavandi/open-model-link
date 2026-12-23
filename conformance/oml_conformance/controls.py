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
