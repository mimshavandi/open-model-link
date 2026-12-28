"""Client helpers on top of a `Transport`: one client per app endpoint id."""

from __future__ import annotations

import json
import re
import time
from dataclasses import dataclass
from typing import Any

from .schemas import assert_valid_component
from .transport import Request, Response, Transport

DEFAULT_TIMEOUT = 10.0

# spec/04-api.md §4.9: error type -> HTTP status.
ERROR_STATUS = {
    "invalid_request": 400,
    "unknown_endpoint": 404,
    "method_not_allowed": 405,
    "manifest_invalid": 400,
    "unsupported_parameter": 400,
    "pairing_failed": 401,
    "offer_used": 409,
    "grant_revoked": 401,
    "invalid_key": 401,
    "outside_grant": 403,
    "consent_required": 403,
    "capability_missing": 404,
    "model_unavailable": 503,
    "rate_limited": 429,
    "queue_busy": 503,
    "queue_full": 503,
    "payload_too_large": 413,
    "job_not_found": 404,
    "cancelled": 499,
    "internal": 500,
}

# A rough check of "A host MUST NOT put ... file paths into error messages" (§4.9).
_PATH_LIKE = re.compile(r"(?:^|[\s'\"(])(?:/(?:home|Users|var|tmp|etc|opt|private|root)/|[A-Za-z]:\\)")


@dataclass
class Result:
    status: int
    headers: dict[str, str]
    body: bytes
    elapsed: float

    def header(self, name: str) -> str | None:
        return self.headers.get(name.lower())

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))

    def describe(self) -> str:
        text = self.body[:500].decode("utf-8", "replace")
        return f"HTTP {self.status}, body: {text}"


class OmlClient:
    def __init__(self, transport: Transport, app_id: str | None, timeout: float = DEFAULT_TIMEOUT):
        self.transport = transport
        self.app_id = app_id
        self.timeout = timeout

    def _request(self, method: str, path: str, json_body: Any, body: bytes | None, headers: dict | None) -> Request:
        h = dict(headers or {})
        if json_body is not None:
            body = json.dumps(json_body).encode("utf-8")
            h.setdefault("Content-Type", "application/json")
        return Request(method=method, path=path, headers=h, body=body or b"")

    def call(
        self,
        method: str,
        path: str,
        json_body: Any = None,
        *,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> Result:
        req = self._request(method, path, json_body, body, headers)
        start = time.monotonic()
        resp = self.transport.open(self.app_id, req, timeout or self.timeout)
        data = resp.read()
        return Result(resp.status, resp.headers, data, time.monotonic() - start)

    def open(
        self,
        method: str,
        path: str,
        json_body: Any = None,
        *,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> Response:
        """Start an exchange and return the response unread, for streaming."""
        req = self._request(method, path, json_body, None, headers)
        return self.transport.open(self.app_id, req, timeout or self.timeout)

    def get(self, path: str, **kw: Any) -> Result:
        return self.call("GET", path, **kw)

    def post(self, path: str, json_body: Any = None, **kw: Any) -> Result:
        return self.call("POST", path, json_body, **kw)

    def get_ok(self, path: str) -> Any:
        r = self.get(path)
        assert r.status == 200, f"GET {path}: expected 200, got {r.describe()}"
        assert_json_content_type(r)
        return r.json()


def assert_json_content_type(r: Result) -> None:
    ctype = (r.header("content-type") or "").split(";")[0].strip().lower()
    assert ctype == "application/json", f"expected Content-Type application/json, got {ctype!r}"


def assert_error(r: Result, error_type: str, *, param: str | None = None) -> dict[str, Any]:
    """Check an error response against spec/04-api.md §4.9 and return its `error` object."""
    expected_status = ERROR_STATUS[error_type]
    assert r.status == expected_status, f"expected HTTP {expected_status} {error_type}, got {r.describe()}"
    assert_json_content_type(r)
    body = r.json()
    assert_valid_component("ErrorResponse", body)
    err = body["error"]
    assert err["type"] == error_type, f"expected error type {error_type!r}, got {err['type']!r}"
    if param is not None:
        assert err.get("param") == param, f"expected error param {param!r}, got {err.get('param')!r}"
    assert not _PATH_LIKE.search(err["message"]), f"error message looks like it holds a file path: {err['message']!r}"
    return err
