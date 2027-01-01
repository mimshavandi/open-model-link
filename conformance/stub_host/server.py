"""Stub host for testing the conformance suite itself.

THIS IS NOT AN IMPLEMENTATION OF OPEN MODEL LINK. It exists only so that the
suite in conformance/tests has something to run against in its own CI. It has
no pairing, no iroh transport, no real models, no persistence and no real
queue. Do not use it as a reference for how a host should be built.

It is not a host, and real apps must never be able to reach it. Anyone on
the same computer can claim to be any app by setting `OML-Test-App`.

What it does:

- serves the loopback test binding only: plain HTTP/1.1 on 127.0.0.1 or ::1,
  the calling app's endpoint id in the `OML-Test-App` header, and it refuses
  to start without `--test-mode`;
- loads its grants from a grants fixture (conformance/fixtures/grants.json);
- answers the Core endpoints and the Chat endpoints (chat completions,
  streaming, embeddings) with spec-shaped responses and errors;
- runs two deterministic "models": `echo-1` and `echo-2` reply with the last
  user message, and `echo-embed-1` returns 8-dimensional vectors derived from
  a hash of the input;
- offers the optional test-mode controls under `/oml-test/v0/` (see the
  README's table), and enforces the per-app request limits.

Standard library only, so it runs without the suite's dependencies.

Run: python -m stub_host --test-mode --grants fixtures/grants.json --port 8765
"""

from __future__ import annotations

import argparse
import base64
import collections
import hashlib
import ipaddress
import itertools
import json
import math
import re
import socket
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import urlsplit

TEST_APP_HEADER = "OML-Test-App"
HOST_ID = hashlib.sha256(b"oml-conformance-stub-host").hexdigest()  # made up, not a real key
MAX_REQUEST_BYTES = 1024 * 1024
MAX_DRAIN_BYTES = 16 * 1024 * 1024
EMBED_DIM = 8
QUEUE_WAIT_LIMIT_S = 60.0

CHAT_MODELS = {"echo-1": "Echo 1", "echo-2": "Echo 2"}
EMBED_MODELS = {"echo-embed-1": "Echo Embed 1"}
MODEL_TYPES = {**{m: "chat" for m in CHAT_MODELS}, **{m: "embeddings" for m in EMBED_MODELS}}

ERROR_STATUS = {
    "invalid_request": 400,
    "manifest_invalid": 400,
    "unknown_endpoint": 404,
    "method_not_allowed": 405,
    "unsupported_parameter": 400,
    "grant_revoked": 401,
    "outside_grant": 403,
    "capability_missing": 404,
    "queue_busy": 503,
    "payload_too_large": 413,
    "rate_limited": 429,
    "consent_required": 403,
    "queue_full": 503,
    "job_not_found": 404,
    "internal": 500,
}

CHAT_SUPPORTED = {
    "model",
    "messages",
    "stream",
    "stream_options",
    "max_completion_tokens",
    "max_tokens",
    "temperature",
    "top_p",
    "stop",
    "seed",
    "presence_penalty",
    "frequency_penalty",
    "response_format",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "n",
}
CHAT_IGNORED = {"user", "metadata", "store"}
JOB_PATH = re.compile(r"^/oml/v0/jobs/([^/]+)(?:/(cancel|events)|/segments/([^/]+))?$")
JOB_KEY = re.compile(r"^[A-Za-z0-9._-]{1,128}$")
JOB_FIELDS = {"capability", "model", "kind", "title", "segments", "output", "options"}
JOB_KINDS = {"speech", "transcription", "chat", "image", "music"}
JOB_EVENT_WAIT_S = 60.0
WAKE_TOKEN = re.compile(r"^[A-Za-z0-9_-]{22,128}$")  # 05 §5.5: the form a host checks
WAKE_MIN_GAP_S = 60.0  # 05 §5.5: at most one wake-up per grant per minute
# 03 §3.7: wake.url follows app.url, as in schemas/manifest.schema.json.
WAKE_URL = re.compile(r"^https://[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*(:[0-9]{1,5})?([/?#][^\s]*)?$")
MESSAGE_FIELDS = {"role", "content", "name", "tool_calls", "tool_call_id"}
ROLES = {"system", "developer", "user", "assistant", "tool"}
EMBED_FIELDS = {"model", "input", "encoding_format", "dimensions"}
# 04 §4.3: what the stub accepts, for features in host information. Taken from the
# sets the requests are checked against, so the two can't differ.
FEATURES = {
    "chat": {
        "constraints": ["json_output", "tool_calls"],
        "request_fields": sorted(CHAT_SUPPORTED - {"model", "messages"}),
    },
    "embeddings": {"constraints": [], "request_fields": sorted(EMBED_FIELDS - {"model", "input"})},
    # `output` is left out: the stub runs only chat jobs, which take none.
    "long-render": {
        "constraints": ["background"],
        "request_fields": sorted(JOB_FIELDS - {"capability", "model", "kind", "segments", "output"}),
    },
}
CONSENT_COOLDOWN_S = 24 * 3600  # 03 §3.4: no new widening for 24 hours after a refusal
# Controls that set one host condition: path -> (State attribute, body field,
# value on DELETE). DELETE returns to the stub's own state.
CONDITION_CONTROLS = {
    "/oml-test/v0/job-estimate": ("job_estimate_hours", "hours", None),
    "/oml-test/v0/job-window": ("window_open", "open", True),
    "/oml-test/v0/power": ("on_battery", "on_battery", False),
    "/oml-test/v0/host-busy": ("host_busy", "busy", False),
}
# The model the stub binds to a capability the user approves in a widening.
DEFAULT_BINDING = {"chat": ["echo-1"], "embeddings": ["echo-embed-1"]}


def canonical_json(value: Any) -> str:
    """JCS (RFC 8785) for the simple manifests in the fixture: ASCII keys,
    integers, and floats whose repr matches ECMAScript. Not a general JCS.

    The suite checks the digest with its own, fuller implementation in
    oml_conformance/jcs.py. The stub keeps a separate one on purpose, so that
    one bug in a shared helper can't hide itself, and so the stub stays
    standard-library only."""
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


class ApiError(Exception):
    def __init__(
        self,
        etype: str,
        message: str,
        param: str | None = None,
        oml: dict | None = None,
        headers: dict[str, str] | None = None,
    ):
        super().__init__(message)
        self.etype, self.message, self.param, self.oml = etype, message, param, oml
        self.headers = headers or {}


class CloseSilently(Exception):
    """End the exchange without writing a response."""


class Grant:
    def __init__(self, role: str, data: dict[str, Any]):
        self.role = role
        self.app_id: str = data["app_id"]
        self.manifest: dict[str, Any] = data["manifest"]
        self.capabilities: dict[str, list[str]] = data["capabilities"]
        self.limits: dict[str, Any] = data["limits"]
        self.expires_at = data.get("expires_at")
        # 05 §5.5: the person turned the wake hook on at approval (the fixture's `wake`),
        # and the manifest asks for it. The token is the app's, set with PUT.
        self.wake_on = bool(data.get("wake")) and "wake" in self.manifest
        self.wake_token: str | None = None
        self.ended = False
        self.grant_id = "grant-" + hashlib.sha256(self.app_id.encode()).hexdigest()[:16]
        self.created_at = "2026-01-01T00:00:00Z"
        self.manifest_caps = {c["id"]: c for c in self.manifest["capabilities"]}
        # 03 §3.4: at most one widening waits for the user; after a refusal, none for 24 hours.
        self.pending: dict[str, Any] | None = None
        self.refused_until = 0.0

    def set_manifest(self, manifest: dict[str, Any], capabilities: dict[str, list[str]]) -> None:
        self.manifest = manifest
        self.manifest_caps = {c["id"]: c for c in manifest["capabilities"]}
        self.capabilities = capabilities

    def to_json(self) -> dict[str, Any]:
        return {
            "grant_id": self.grant_id,
            "app_id": self.app_id,
            "host_id": HOST_ID,
            "manifest_digest": hashlib.sha256(canonical_json(self.manifest).encode()).hexdigest(),
            "capabilities": [
                {"id": cid, "type": self.manifest_caps[cid]["type"], "models": list(models)}
                for cid, models in self.capabilities.items()
            ],
            "limits": self.limits,
            "pending_manifest": None
            if self.pending is None
            else {k: self.pending[k] for k in ("pending_id", "manifest_digest", "requested_at")},
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "wake": {"url": self.manifest["wake"]["url"], "token_set": self.wake_token is not None}
            if self.wake_on
            else None,
        }

    def wake_off(self) -> None:
        """05 §5.5: the hook is off; the token goes with it."""
        self.wake_on = False
        self.wake_token = None


class State:
    def __init__(self, fixture: dict[str, Any]):
        self.grants = {g["app_id"]: Grant(role, g) for role, g in fixture["grants"].items()}
        self.cond = threading.Condition()
        self.hold_active = False
        self.hold_estimate: int | None = None
        self.hold_position = 1
        self.queue: dict[str, list[dict[str, Any]]] = {}
        self.ids = itertools.count(1)
        self.jobs: dict[str, dict[str, Any]] = {}
        self.job_hold = False
        # Host conditions the test-mode controls set; these defaults stand for
        # the stub's own state (05 §5.2.2, §5.4).
        self.job_estimate_hours: float | None = None  # None: no estimate of a job's length
        self.window_open = True  # every idle_only and daily window is open now
        self.on_battery = False
        self.host_busy = False
        # Per-app request limits (05 §5.4): start times in the last minute, and requests in flight.
        self.starts: dict[str, collections.deque[float]] = {}
        self.inflight: dict[str, int] = {}
        # 05 §5.5: wake-ups. The stub never sends one: it records what it would send
        # (or why it refused), for the wake-ups control. Per grant: when the last was
        # sent, and whether one is waiting for the minute to pass.
        self.wake_ups: list[dict[str, Any]] = []
        self.wake_last: dict[str, float] = {}
        self.wake_waiting: set[str] = set()
        self.listening: dict[str, int] = {}  # job id -> event streams open

    def end_grant(self, app_id: str) -> bool:
        with self.cond:
            g = self.grants.get(app_id)
            if g is None:
                return False
            g.ended = True
            g.wake_off()  # 05 §5.5: nothing is sent after the grant ends
            self.queue.pop(app_id, None)
            # spec/01-pairing.md §1.6: the app's jobs and results go with the grant.
            for job_id in [j for j, job in self.jobs.items() if job["app_id"] == app_id]:
                del self.jobs[job_id]
            self.cond.notify_all()
            return True


def _is_loopback(host: str) -> bool:
    """Only the loopback IP literals, as in oml_conformance/loopback.py."""
    return host in ("127.0.0.1", "::1")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "oml-conformance-stub/0.1"
    state: State  # set on the class by make_server
    verbose = False
    counted = False  # this exchange counts as a short request in flight (05 §5.4)

    # --- plumbing -----------------------------------------------------------

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        if self.verbose:
            sys.stderr.write("stub: " + (format % args) + "\n")

    def do_GET(self) -> None:
        self._dispatch("GET")

    def do_POST(self) -> None:
        self._dispatch("POST")

    def do_DELETE(self) -> None:
        self._dispatch("DELETE")

    def do_PUT(self) -> None:
        self._dispatch("PUT")

    def do_PATCH(self) -> None:
        self._dispatch("PATCH")

    def _allowed_hosts(self) -> set[str]:
        host, port = self.server.server_address[:2]
        return {f"[{host}]:{port}" if ":" in host else f"{host}:{port}"}

    def _dispatch(self, method: str) -> None:
        self.close_connection = True
        try:
            # Loopback binding rules: Host must be this loopback authority
            # (against DNS rebinding) and browsers (Origin) are refused.
            if self.headers.get("Host") not in self._allowed_hosts() or "Origin" in self.headers:
                raise CloseSilently()
            path = urlsplit(self.path).path
            if path.startswith("/oml-test/v0/"):
                self._admin(method, path)
                return
            app_id = self.headers.get(TEST_APP_HEADER)
            grant = self.state.grants.get(app_id or "")
            if grant is None:
                raise CloseSilently()  # spec/02-transport.md §2.6: close without an answer
            if grant.ended:
                raise ApiError("grant_revoked", "This app's grant has ended. Pair again with a fresh offer.")
            self._route(method, path, grant)
        except CloseSilently:
            return
        except ApiError as e:
            self._send_error(e)
        except BrokenPipeError:
            return

    def _read_body(self) -> bytes:
        length = self.headers.get("Content-Length")
        if self.headers.get("Transfer-Encoding"):
            raise ApiError("invalid_request", "This stub needs Content-Length on request bodies.")
        if length is None:
            return b""
        if not length.isdigit():  # also refuses negative values
            raise ApiError("invalid_request", "Content-Length is not a non-negative number.")
        n = int(length)
        if n > MAX_REQUEST_BYTES:
            self._discard_body()
            raise ApiError(
                "payload_too_large",
                "The request is larger than this host accepts.",
                oml={"max_bytes": MAX_REQUEST_BYTES},
            )
        return self.rfile.read(n)

    def _discard_body(self) -> None:
        """Drain a bounded amount, so the client can read the answer. Past
        MAX_DRAIN_BYTES the stub answers and closes without reading."""
        length = self.headers.get("Content-Length") or ""
        remaining = int(length) if length.isdigit() and int(length) <= MAX_DRAIN_BYTES else 0
        while remaining > 0:
            chunk = self.rfile.read(min(remaining, 65536))
            if not chunk:
                break
            remaining -= len(chunk)

    def _json_body(self) -> dict[str, Any]:
        raw = self._read_body()
        ctype = (self.headers.get("Content-Type") or "").split(";")[0].strip().lower()
        if ctype != "application/json":
            raise ApiError("invalid_request", "The body must be application/json.")
        try:
            body = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            raise ApiError("invalid_request", "The body is not valid JSON.") from None
        if not isinstance(body, dict):
            raise ApiError("invalid_request", "The body must be a JSON object.")
        return body

    def _send_json(self, status: int, obj: Any, headers: dict[str, str] | None = None) -> None:
        data = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)

    def _send_empty(self, status: int) -> None:
        self.send_response(status)
        self.send_header("Connection", "close")
        if status != 204:
            self.send_header("Content-Length", "0")
        self.end_headers()

    def _send_error(self, e: ApiError) -> None:
        err: dict[str, Any] = {"type": e.etype, "code": e.etype, "message": e.message, "param": e.param}
        if e.oml:
            err["oml"] = e.oml
        self._send_json(ERROR_STATUS[e.etype], {"error": err}, e.headers)

    # --- test-mode controls -------------------------------------------------

    def _admin(self, method: str, path: str) -> None:
        st = self.state
        if method == "GET" and path == "/oml-test/v0/controls":
            controls = ["queue-hold", "revoke", "job-hold", "job-user", "job-approval", "restart"]
            controls += ["job-estimate", "job-window", "power", "host-busy", "manifest-consent", "wake-ups"]
            self._send_json(200, {"controls": controls})
        elif method == "GET" and path == "/oml-test/v0/wake-ups":
            with st.cond:
                out = [dict(w) for w in st.wake_ups]
                held = sorted(g.app_id for g in st.grants.values() if g.wake_token is not None)
            self._send_json(200, {"wake_ups": out, "tokens_held": held})
        elif method == "DELETE" and path == "/oml-test/v0/wake-ups":
            with st.cond:
                st.wake_ups.clear()
            self._send_empty(204)
        elif method == "POST" and path == "/oml-test/v0/queue-hold":
            body = self._json_body()
            with st.cond:
                st.hold_active = True
                st.hold_estimate = body.get("estimated_wait_ms")
                st.hold_position = int(body.get("position", 1))
                st.cond.notify_all()
            self._send_empty(204)
        elif method == "GET" and path == "/oml-test/v0/queue-hold":
            with st.cond:
                held = sum(len(items) for items in st.queue.values()) if st.hold_active else 0
            self._send_json(200, {"held": held})
        elif method == "DELETE" and path == "/oml-test/v0/queue-hold":
            self._read_body()
            with st.cond:
                st.hold_active = False
                st.cond.notify_all()
            self._send_empty(204)
        elif method == "POST" and path == "/oml-test/v0/job-hold":
            self._read_body()
            with st.cond:
                st.job_hold = True
            self._send_empty(204)
        elif method == "DELETE" and path == "/oml-test/v0/job-hold":
            self._read_body()
            with st.cond:
                st.job_hold = False
                for job in st.jobs.values():
                    self._render(job, len(job["segments"]))
            self._send_empty(204)
        elif method == "POST" and path == "/oml-test/v0/job-step":
            body = self._json_body()
            with st.cond:
                job = st.jobs.get(str(body.get("job_id")))
                if job is not None:
                    self._render(job, int(body.get("segments", 1)))
            if job is None:
                self._send_json(404, {"error": "no such job"})
            else:
                self._send_empty(204)
        elif method == "POST" and path in ("/oml-test/v0/job-user", "/oml-test/v0/job-approval"):
            body = self._json_body()
            with st.cond:
                job = st.jobs.get(str(body.get("job_id")))
                done = job is not None and (
                    self._user_action(job, body.get("action"))
                    if path.endswith("job-user")
                    else self._approval(job, body.get("choice"), body.get("start_in_ms"))
                )
            if done:
                self._send_empty(204)
            else:
                self._send_json(404, {"error": "no such job in a state that allows this"})
        elif method == "POST" and path == "/oml-test/v0/restart":
            # As after a crash. The stub keeps no jobs across a real restart, so it
            # marks every unfinished job failed with host_restarted (05 §5.2.2).
            # Done segments keep their results.
            self._read_body()
            with st.cond:
                st.job_hold = False
                for job in st.jobs.values():
                    if job["state"] not in ("completed", "failed", "cancelled"):
                        job["error"] = {
                            "type": "internal",
                            "code": "internal",
                            "message": "The host restarted and couldn't keep this job.",
                            "param": None,
                            "oml": {"reason": "host_restarted"},
                        }
                        self._end_job(job, "failed", None)
                st.cond.notify_all()
            self._send_empty(204)
        elif method in ("POST", "DELETE") and path in CONDITION_CONTROLS:
            attr, field, default = CONDITION_CONTROLS[path]
            if method == "POST":
                value = self._json_body().get(field)
                if isinstance(default, bool):
                    ok = isinstance(value, bool)
                else:
                    ok = isinstance(value, (int, float)) and not isinstance(value, bool) and value >= 0
                if not ok:
                    self._send_json(400, {"error": f"{field} has the wrong type"})
                    return
            else:
                self._read_body()
                value = default
            with st.cond:
                setattr(st, attr, value)
                for job in st.jobs.values():
                    self._reconcile(job)
            self._send_empty(204)
        elif method == "POST" and path == "/oml-test/v0/manifest-consent":
            body = self._json_body()
            g = st.grants.get(str(body.get("app_id")))
            with st.cond:
                done = g is not None and not g.ended and g.pending is not None
                if done and body.get("choice") == "approve":
                    # Provisional: the person approves every capability of the new
                    # manifest; existing bindings stay, new capabilities get the
                    # stub's model of their type (on a real host the person picks).
                    new = g.pending["manifest"]
                    caps = {
                        c["id"]: g.capabilities.get(c["id"], DEFAULT_BINDING.get(c["type"], []))
                        for c in new["capabilities"]
                    }
                    g.set_manifest(new, caps)
                    g.pending = None
                elif done and body.get("choice") == "refuse":
                    g.pending = None
                    g.refused_until = time.monotonic() + CONSENT_COOLDOWN_S
                else:
                    done = False
            if done:
                self._send_empty(204)
            else:
                self._send_json(404, {"error": "no widening waiting for that app, or an unknown choice"})
        elif method == "POST" and path == "/oml-test/v0/revoke":
            body = self._json_body()
            if st.end_grant(str(body.get("app_id"))):
                self._send_empty(204)
            else:
                self._send_json(404, {"error": "no such grant"})
        else:
            self._send_json(404, {"error": "no such control"})

    # --- API ------------------------------------------------------------------

    def _methods_for(self, path: str) -> dict[str, Any]:
        """The handlers a path has, by method; empty if the stub doesn't serve it."""
        fixed = {
            "/oml/v0/host": {"GET": self._host},
            "/oml/v0/grant": {"GET": self._grant, "DELETE": self._end_grant},
            "/oml/v0/grant/manifest": {"POST": self._update_manifest},
            "/oml/v0/grant/wake": {"PUT": self._set_wake_token, "DELETE": self._delete_wake_token},
            "/oml/v0/capabilities": {"GET": self._capabilities},
            "/oml/v0/queue": {"GET": self._queue},
            "/v1/models": {"GET": self._models},
            "/v1/chat/completions": {"POST": self._chat},
            "/v1/embeddings": {"POST": self._embeddings},
            "/oml/v0/jobs": {"GET": self._list_jobs, "POST": self._create_job},
        }
        if path in fixed:
            return fixed[path]
        m = JOB_PATH.match(path)
        if m is None:
            return {}
        job_id, sub, key = m.groups()
        if key is not None:
            return {"GET": lambda g: self._segment_result(g, job_id, key)}
        if sub is None:
            return {"GET": lambda g: self._get_job(g, job_id), "DELETE": lambda g: self._delete_job(g, job_id)}
        if sub == "cancel":
            return {"POST": lambda g: self._cancel_job(g, job_id)}
        return {"GET": lambda g: self._job_events(g, job_id)}

    def _route(self, method: str, path: str, grant: Grant) -> None:
        methods = self._methods_for(path)
        handler = methods.get(method)
        if handler is None:
            # spec/04-api.md §4.9: the path and the method are checked first.
            self._discard_body()
            allowed = sorted(methods)
            if allowed:
                raise ApiError(
                    "method_not_allowed", f"{path} does not accept {method}.", headers={"Allow": ", ".join(allowed)}
                )
            raise ApiError("unknown_endpoint", f"This host does not serve {path}.")
        try:
            handler(grant)
        finally:
            if self.counted:
                self._end_request(grant)

    def _host(self, grant: Grant) -> None:
        self._send_json(
            200,
            {
                "name": "OML conformance stub",
                "implementation": {"name": "oml-conformance-stub", "version": "0.1.0"},
                "versions": ["0.1"],
                "profiles": ["core", "chat", "jobs"],
                "relay": None,
                "max_request_bytes": MAX_REQUEST_BYTES,
                "job_result_retention_seconds": 86400,
                "long_jobs_paused_reason": None,
                "features": FEATURES,
            },
        )

    def _grant(self, grant: Grant) -> None:
        self._send_json(200, grant.to_json())

    def _end_grant(self, grant: Grant) -> None:
        self.state.end_grant(grant.app_id)
        self._send_empty(204)

    # --- manifest updates (spec/03-manifest.md §3.4) --------------------------

    @staticmethod
    def _manifest_problem(manifest: dict[str, Any]) -> tuple[str, str] | None:
        """A few of the checks of 03 §3.1, enough for the suite's own manifests.
        Not the full schema: the stub stays standard-library only."""
        if not isinstance(manifest.get("app"), dict) or not isinstance(manifest.get("purpose"), str):
            return "app", "The manifest needs app and purpose."
        caps = manifest.get("capabilities")
        if not isinstance(caps, list) or not caps or not all(isinstance(c, dict) for c in caps):
            return "capabilities", "The manifest needs capabilities."
        ids = [c.get("id") for c in caps]
        for i, c in enumerate(caps):
            if not isinstance(c.get("id"), str) or not isinstance(c.get("type"), str):
                return f"capabilities[{i}]", "Each capability needs an id and a type."
            if ids.count(c["id"]) > 1:
                return f"capabilities[{i}].id", "Capability ids must be unique."
            if c["type"] == "long-render":
                for_ids = (c.get("constraints") or {}).get("for")
                if not isinstance(for_ids, list) or any(f not in ids for f in for_ids):
                    return f"capabilities[{i}].constraints.for", "A long-render names capabilities of the manifest."
        if "wake" in manifest:
            wake = manifest["wake"]
            url = wake.get("url") if isinstance(wake, dict) and set(wake) == {"url"} else None
            if not isinstance(url, str) or len(url) > 512 or not WAKE_URL.match(url):
                return "wake.url", "A wake URL is an https:// URL with a host name (03 §3.7)."
        return None

    @staticmethod
    def _only_removes(old: dict[str, Any], new: dict[str, Any]) -> bool:
        """03 §3.4: narrowing only removes capabilities and changes nothing else.
        Provisional: a manifest equal to the current one counts as narrowing,
        as it removes nothing and changes nothing; the spec doesn't say."""
        old_caps = {c["id"]: c for c in old["capabilities"]}
        if any(old_caps.get(c["id"]) != c for c in new["capabilities"]):
            return False
        if "wake" in new and new["wake"] != old.get("wake"):
            return False  # adding wake or changing its URL widens
        rest = lambda m: {k: v for k, v in m.items() if k not in ("capabilities", "wake")}  # noqa: E731
        return rest(old) == rest(new)

    def _update_manifest(self, grant: Grant) -> None:
        manifest = self._json_body()
        problem = self._manifest_problem(manifest)
        if problem is not None:
            raise ApiError("manifest_invalid", problem[1], problem[0])
        st = self.state
        with st.cond:
            if self._only_removes(grant.manifest, manifest):
                ids = {c["id"] for c in manifest["capabilities"]}
                grant.set_manifest(manifest, {c: m for c, m in grant.capabilities.items() if c in ids})
                if "wake" not in manifest:
                    grant.wake_off()  # 03 §3.4: removing wake turns the hook off
                out = grant.to_json()
                status = 200
            else:
                wait = grant.refused_until - time.monotonic()
                if wait > 0:
                    raise ApiError(
                        "consent_required",
                        "The user refused a change to this app's manifest recently. Try again later.",
                        oml={"retry_after_ms": int(wait * 1000)},
                    )
                # Widening: it waits for the user, and replaces any earlier one.
                pending_id = f"pending_{next(st.ids)}"
                grant.pending = {
                    "pending_id": pending_id,
                    "manifest_digest": hashlib.sha256(canonical_json(manifest).encode()).hexdigest(),
                    "requested_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    "manifest": manifest,
                }
                out = {"pending_id": pending_id}
                status = 202
        self._send_json(status, out)

    # --- per-app request limits (spec/05-jobs-and-queue.md §5.4) ---------------
    #
    # Provisional: "short requests" are taken to be model requests (chat and
    # embeddings here), not reads such as GET /oml/v0/grant or /oml/v0/queue.
    # The minute is a sliding one.

    def _start_request(self, grant: Grant) -> None:
        st = self.state
        now = time.monotonic()
        with st.cond:
            starts = st.starts.setdefault(grant.app_id, collections.deque())
            while starts and now - starts[0] >= 60:
                starts.popleft()
            if st.inflight.get(grant.app_id, 0) >= grant.limits["max_concurrent_requests"]:
                raise ApiError(
                    "rate_limited",
                    "This app has as many requests in flight as it may.",
                    oml={"limit": "max_concurrent_requests"},
                )
            if len(starts) >= grant.limits["requests_per_minute"]:
                wait_ms = int((60 - (now - starts[0])) * 1000) + 1
                raise ApiError(
                    "rate_limited",
                    "This app has sent as many requests this minute as it may.",
                    oml={"limit": "requests_per_minute", "retry_after_ms": wait_ms},
                    headers={"Retry-After": str(math.ceil(wait_ms / 1000))},
                )
            starts.append(now)
            st.inflight[grant.app_id] = st.inflight.get(grant.app_id, 0) + 1
            self.counted = True

    def _end_request(self, grant: Grant) -> None:
        with self.state.cond:
            self.state.inflight[grant.app_id] -= 1
            self.counted = False

    def _capabilities(self, grant: Grant) -> None:
        caps = []
        for cid, models in grant.capabilities.items():
            ctype = grant.manifest_caps[cid]["type"]
            entry: dict[str, Any] = {
                "id": cid,
                "type": ctype,
                "status": "ready" if models else "missing",
                "models": [self._model_info(m) for m in models],
            }
            if not models:
                entry["host_link"] = f"omlstub://models/add?capability={ctype}"
            caps.append(entry)
        self._send_json(200, {"capabilities": caps})

    @staticmethod
    def _model_info(model_id: str) -> dict[str, Any]:
        info: dict[str, Any] = {
            "id": model_id,
            "name": CHAT_MODELS.get(model_id) or EMBED_MODELS.get(model_id, model_id),
            "runs_on": "this_computer",
            "loaded": True,
            "fit": {"rating": "good", "measured": False},
            "languages": ["en"],
        }
        if model_id in CHAT_MODELS:
            info["context_tokens"] = 4096
        return info

    def _queue(self, grant: Grant) -> None:
        with self.state.cond:
            items = [dict(i) for i in self.state.queue.get(grant.app_id, [])]
            host_state = "busy" if self.state.hold_active else "idle"
        self._send_json(200, {"items": items, "host_state": host_state})

    def _models(self, grant: Grant) -> None:
        seen: list[str] = []
        for models in grant.capabilities.values():
            for m in models:
                if m not in seen:
                    seen.append(m)
        data = [{"id": m, "object": "model", "created": 1767225600, "owned_by": "oml-conformance-stub"} for m in seen]
        self._send_json(200, {"object": "list", "data": data})

    # --- grant checks (spec/03-manifest.md §3.4) ------------------------------

    def _resolve(self, grant: Grant, model: str, types: set[str]) -> tuple[str, str | None]:
        """Return (capability id, model id or None if none is bound), or raise outside_grant."""
        cap = grant.manifest_caps.get(model)
        if cap is not None:
            info = {"capability": {"id": cap["id"], "type": cap["type"]}}
            if cap["type"] not in types or model not in grant.capabilities:
                raise ApiError("outside_grant", "This app's grant does not cover that capability here.", "model", info)
            bound = grant.capabilities[model]
            return model, bound[0] if bound else None
        for cid, models in grant.capabilities.items():
            if model in models and grant.manifest_caps[cid]["type"] in types:
                return cid, model
        raise ApiError("outside_grant", "That model is not bound to this app for this capability.", "model")

    @staticmethod
    def _require_model(grant: Grant, cap_id: str, model: str | None) -> str:
        """spec/03-manifest.md §3.6: a granted capability with no bound model."""
        if model is None:
            ctype = grant.manifest_caps[cap_id]["type"]
            raise ApiError(
                "capability_missing",
                "Your computer has no model for this capability yet. Open the host on your computer to add one.",
                "model",
                {"capability": {"id": cap_id, "type": ctype}, "host_link": f"omlstub://models/add?capability={ctype}"},
            )
        return model

    def _max_wait(self) -> int | None:
        raw = self.headers.get("OML-Max-Wait")
        if raw is None:
            return None
        if not raw.isdigit():
            raise ApiError("invalid_request", "OML-Max-Wait must be a number of milliseconds.", "OML-Max-Wait")
        return int(raw)

    # --- queue (simulated; spec/05-jobs-and-queue.md) --------------------------

    def _enter_queue(self, grant: Grant, max_wait: int | None) -> dict[str, Any] | None:
        st = self.state
        with st.cond:
            if not st.hold_active:
                return None
            est = st.hold_estimate
            # 05 §5.1: a held queue means the work won't start at once; with no
            # estimate the host can't promise the app's limit, so queue_busy.
            if max_wait is not None and (est is None or est > max_wait):
                raise ApiError(
                    "queue_busy",
                    "The wait is longer than this request allows.",
                    oml={"position": st.hold_position, "estimated_wait_ms": est},
                )
            item = {
                "kind": "request",
                "id": f"req_{next(st.ids)}",
                "position": st.hold_position,
                "estimated_wait_ms": est,
                "basis": "rough" if est is not None else None,
            }
            st.queue.setdefault(grant.app_id, []).append(item)
            return item

    def _wait_in_queue(
        self, grant: Grant, item: dict[str, Any] | None, on_tick: Any = None, headers_sent: bool = False
    ) -> None:
        if item is None:
            return
        st = self.state
        deadline = time.monotonic() + QUEUE_WAIT_LIMIT_S
        try:
            with st.cond:
                while st.hold_active and not grant.ended and time.monotonic() < deadline:
                    if on_tick is not None:
                        on_tick(item)
                    st.cond.wait(0.5)
                if grant.ended:
                    # Revoked while waiting (spec/01-pairing.md §1.6): answer
                    # grant_revoked, or end the stream if it has begun.
                    if headers_sent:
                        raise CloseSilently()
                    raise ApiError("grant_revoked", "This app's grant has ended. Pair again with a fresh offer.")
        finally:
            with st.cond:
                items = st.queue.get(grant.app_id, [])
                if item in items:
                    items.remove(item)

    # --- chat (spec/04-api.md §4.5) -------------------------------------------

    # The checks run in the order of spec/04-api.md §4.9: invalid_request,
    # outside_grant, capability_missing, unsupported_parameter, then the queue.

    @staticmethod
    def _chat_without_nulls(body: dict[str, Any]) -> dict[str, Any]:
        """§4.1: a field whose value is null is treated as absent, at every level
        of the objects the spec defines (not inside JSON the app passes as data)."""

        def drop(obj: Any) -> Any:
            return {k: v for k, v in obj.items() if v is not None} if isinstance(obj, dict) else obj

        body = drop(body)
        if isinstance(body.get("messages"), list):
            messages = []
            for m in body["messages"]:
                m = drop(m)
                if isinstance(m, dict) and isinstance(m.get("content"), list):
                    m["content"] = [drop(part) for part in m["content"]]
                messages.append(m)
            body["messages"] = messages
        for key in ("stream_options", "response_format"):
            if key in body:
                body[key] = drop(body[key])
        if isinstance(body.get("tools"), list):
            tools = []
            for t in body["tools"]:
                t = drop(t)
                if isinstance(t, dict) and "function" in t:
                    t["function"] = drop(t["function"])
                tools.append(t)
            body["tools"] = tools
        return body

    def _validate_chat(self, body: dict[str, Any]) -> None:
        """invalid_request: the request can't be read."""
        if not isinstance(body.get("model"), str) or not body["model"]:
            raise ApiError("invalid_request", "model is required.", "model")
        messages = body.get("messages")
        if not isinstance(messages, list) or not messages:
            raise ApiError("invalid_request", "messages must be a non-empty array.", "messages")
        for i, m in enumerate(messages):
            if not isinstance(m, dict) or m.get("role") not in ROLES:
                raise ApiError("invalid_request", "Each message needs a valid role.", f"messages[{i}].role")
            content = m.get("content")
            if isinstance(content, list):
                for j, part in enumerate(content):
                    ptype = part.get("type") if isinstance(part, dict) else None
                    if ptype == "text" and isinstance(part.get("text"), str):
                        continue
                    if ptype == "image_url" and isinstance(part.get("image_url"), dict):
                        continue
                    raise ApiError("invalid_request", "Unknown content part.", f"messages[{i}].content[{j}]")
            elif content is not None and not isinstance(content, str):
                raise ApiError("invalid_request", "content must be a string or an array.", f"messages[{i}].content")
        for key in ("max_completion_tokens", "max_tokens", "seed"):
            if key in body and (not isinstance(body[key], int) or isinstance(body[key], bool)):
                raise ApiError("invalid_request", f"{key} must be an integer.", key)
        for key in ("max_completion_tokens", "max_tokens"):
            if key in body and body[key] < 1:
                raise ApiError("invalid_request", f"{key} must be at least 1.", key)
        if "stream" in body and not isinstance(body["stream"], bool):
            raise ApiError("invalid_request", "stream must be true or false.", "stream")
        if "stop" in body and not isinstance(body["stop"], (str, list)):
            raise ApiError("invalid_request", "stop must be a string or an array.", "stop")
        for key in ("stream_options", "response_format"):
            if key in body and not isinstance(body[key], dict):
                raise ApiError("invalid_request", f"{key} must be an object.", key)
        rf = body.get("response_format")
        if rf is not None and rf.get("type") not in ("text", "json_object", "json_schema"):
            raise ApiError("invalid_request", "Unknown response_format type.", "response_format.type")
        tools = body.get("tools")
        if tools is not None and not (isinstance(tools, list) and all(isinstance(t, dict) for t in tools)):
            raise ApiError("invalid_request", "tools must be an array of objects.", "tools")

    def _chat_constraint(self, body: dict[str, Any], grant: Grant, cap_id: str) -> None:
        """outside_grant: grant constraints (§4.5)."""
        cap = grant.manifest_caps[cap_id]
        if cap["type"] != "vision":
            for i, m in enumerate(body["messages"]):
                for j, part in enumerate(m["content"] if isinstance(m.get("content"), list) else []):
                    if part.get("type") == "image_url":
                        raise ApiError(
                            "outside_grant",
                            "Image parts need a vision capability.",
                            f"messages[{i}].content[{j}]",
                            oml={"capability": {"id": cap_id, "type": cap["type"]}},
                        )
        constraints = cap.get("constraints", {})
        rf = body.get("response_format")
        if rf is not None and rf.get("type") in ("json_object", "json_schema") and not constraints.get("json_output"):
            raise ApiError("outside_grant", "JSON output needs the json_output constraint.", "response_format")
        for key in ("tools", "tool_choice", "parallel_tool_calls"):
            if key in body and not constraints.get("tool_calls"):
                raise ApiError("outside_grant", "Tools need the tool_calls constraint.", key)

    @staticmethod
    def _unknown(obj: dict[str, Any], known: set[str], path: str) -> None:
        for key in obj:
            if key not in known:
                raise ApiError("unsupported_parameter", f"This host does not support '{path}{key}'.", f"{path}{key}")

    def _unsupported_chat(self, body: dict[str, Any]) -> None:
        """unsupported_parameter: fields this host doesn't support, at every level (§4.1)."""
        self._unknown(body, CHAT_SUPPORTED | CHAT_IGNORED, "")
        if "stream_options" in body:
            self._unknown(body["stream_options"], {"include_usage"}, "stream_options.")
        for i, m in enumerate(body["messages"]):
            self._unknown(m, MESSAGE_FIELDS, f"messages[{i}].")
            if isinstance(m.get("content"), list):
                for j, part in enumerate(m["content"]):
                    if part["type"] == "image_url":
                        raise ApiError(
                            "unsupported_parameter", "This stub has no vision models.", f"messages[{i}].content[{j}]"
                        )
                    self._unknown(part, {"type", "text"}, f"messages[{i}].content[{j}].")
        rf = body.get("response_format")
        if rf is not None:
            self._unknown(rf, {"type", "json_schema"}, "response_format.")
            if isinstance(rf.get("json_schema"), dict):
                # Its `schema` is the app's data and is not checked (§4.1).
                self._unknown(rf["json_schema"], {"name", "description", "schema", "strict"}, "response_format.json_schema.")
        for i, t in enumerate(body.get("tools", [])):
            self._unknown(t, {"type", "function"}, f"tools[{i}].")
            if t.get("type") != "function":
                raise ApiError("unsupported_parameter", "Only function tools are supported.", f"tools[{i}].type")
            if isinstance(t.get("function"), dict):
                # Its `parameters` is the app's data and is not checked (§4.1).
                self._unknown(t["function"], {"name", "description", "parameters", "strict"}, f"tools[{i}].function.")
        if "n" in body and body["n"] != 1:
            raise ApiError("unsupported_parameter", "Only n = 1 is supported.", "n")

    @staticmethod
    def _text_of(content: Any) -> str:
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            return " ".join(p.get("text", "") for p in content if isinstance(p, dict))
        return ""

    def _echo(self, body: dict[str, Any]) -> tuple[list[str], str, dict[str, int]]:
        messages = body["messages"]
        last_user = next((m for m in reversed(messages) if m["role"] == "user"), messages[-1])
        reply = "echo: " + self._text_of(last_user.get("content"))
        finish = "stop"
        stops = body.get("stop") or []
        for s in [stops] if isinstance(stops, str) else stops:
            if s and s in reply:
                reply = reply[: reply.index(s)]
        words = reply.split()
        limit = body.get("max_completion_tokens") or body.get("max_tokens")
        if limit is not None and len(words) > limit:
            words, finish = words[:limit], "length"
        prompt_tokens = sum(len(self._text_of(m.get("content")).split()) for m in messages)
        usage = {"prompt_tokens": prompt_tokens, "completion_tokens": len(words), "total_tokens": prompt_tokens + len(words)}
        return words, finish, usage

    def _chat(self, grant: Grant) -> None:
        body = self._chat_without_nulls(self._json_body())
        self._validate_chat(body)
        max_wait = self._max_wait()
        cap_id, model = self._resolve(grant, body["model"], {"chat", "vision"})
        self._chat_constraint(body, grant, cap_id)
        model = self._require_model(grant, cap_id, model)
        self._unsupported_chat(body)
        self._start_request(grant)
        item = self._enter_queue(grant, max_wait)
        words, finish, usage = self._echo(body)
        created = int(time.time())
        cid = f"chatcmpl-stub-{next(self.state.ids)}"
        if not body.get("stream"):
            self._wait_in_queue(grant, item)
            self._send_json(
                200,
                {
                    "id": cid,
                    "object": "chat.completion",
                    "created": created,
                    "model": model,
                    "choices": [
                        {"index": 0, "message": {"role": "assistant", "content": " ".join(words)}, "finish_reason": finish}
                    ],
                    "usage": usage,
                },
            )
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        if self.headers.get("OML-Queue-Events") == "1":

            def tick(it: dict[str, Any]) -> None:
                fields = {"position": it["position"], "estimated_wait_ms": it["estimated_wait_ms"]}
                self._write_chunk(f": oml-queue {json.dumps(fields)}\n\n".encode())

            self._wait_in_queue(grant, item, tick, headers_sent=True)
        else:
            self._wait_in_queue(grant, item, headers_sent=True)
        base = {"id": cid, "object": "chat.completion.chunk", "created": created, "model": model}
        self._event({**base, "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None}]})
        for i, w in enumerate(words):
            text = w if i == 0 else " " + w
            self._event({**base, "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}]})
        self._event({**base, "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]})
        if (body.get("stream_options") or {}).get("include_usage"):
            self._event({**base, "choices": [], "usage": usage})
        self._write_chunk(b"data: [DONE]\n\n")
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()

    def _write_chunk(self, data: bytes) -> None:
        self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
        self.wfile.flush()

    def _event(self, obj: dict[str, Any]) -> None:
        self._write_chunk(b"data: " + json.dumps(obj).encode() + b"\n\n")

    # --- embeddings (spec/04-api.md §4.6) -------------------------------------

    def _embeddings(self, grant: Grant) -> None:
        body = {k: v for k, v in self._json_body().items() if v is not None}
        # In the order of spec/04-api.md §4.9, as for chat.
        if not isinstance(body.get("model"), str):
            raise ApiError("invalid_request", "model is required.", "model")
        inp = body.get("input")
        token_arrays = isinstance(inp, list) and inp and all(isinstance(x, (int, list)) for x in inp)
        if isinstance(inp, str):
            inputs = [inp]
        elif isinstance(inp, list) and inp and all(isinstance(x, str) for x in inp):
            inputs = inp
        elif not token_arrays:
            raise ApiError("invalid_request", "input must be a string or an array of strings.", "input")
        fmt = body.get("encoding_format", "float")
        if fmt not in ("float", "base64"):
            raise ApiError("invalid_request", "encoding_format must be float or base64.", "encoding_format")
        max_wait = self._max_wait()
        cap_id, model = self._resolve(grant, body["model"], {"embeddings"})
        model = self._require_model(grant, cap_id, model)
        self._unknown(body, EMBED_FIELDS, "")
        if token_arrays:
            raise ApiError("unsupported_parameter", "Token-array input is not supported.", "input")
        if "dimensions" in body and body["dimensions"] != EMBED_DIM:
            raise ApiError("unsupported_parameter", f"This model only has {EMBED_DIM} dimensions.", "dimensions")
        self._start_request(grant)
        item = self._enter_queue(grant, max_wait)
        self._wait_in_queue(grant, item)
        data = []
        for i, text in enumerate(inputs):
            digest = hashlib.sha256(text.encode("utf-8")).digest()
            vec = [(b - 127.5) / 127.5 for b in digest[:EMBED_DIM]]
            emb: Any = vec if fmt == "float" else base64.b64encode(struct.pack(f"<{EMBED_DIM}f", *vec)).decode()
            data.append({"object": "embedding", "index": i, "embedding": emb})
        tokens = sum(len(t.split()) for t in inputs)
        self._send_json(
            200,
            {"object": "list", "data": data, "model": model, "usage": {"prompt_tokens": tokens, "total_tokens": tokens}},
        )

    # --- jobs (spec/05-jobs-and-queue.md §5.2), chat kind only ----------------
    #
    # Segments run at once, unless the job-hold control holds them; then
    # job-step runs them one by one. Events are kept per job, so an event
    # stream sends what happens after it opens.

    @staticmethod
    def _prefixed(i: int, check: Any, body: dict[str, Any]) -> None:
        """Run a chat check on a segment's input, with `param` as its path in the job."""
        try:
            check(body)
        except ApiError as e:
            if e.param:
                e.param = f"segments[{i}].input.{e.param}"
            raise

    def _create_job(self, grant: Grant) -> None:
        st = self.state
        body = {k: v for k, v in self._json_body().items() if v is not None}
        # invalid_request
        if not isinstance(body.get("capability"), str) or not body["capability"]:
            raise ApiError("invalid_request", "capability is required.", "capability")
        if "model" in body and not isinstance(body["model"], str):
            raise ApiError("invalid_request", "model must be a string.", "model")
        if body.get("kind") not in JOB_KINDS:
            raise ApiError("invalid_request", "kind is required.", "kind")
        segments = body.get("segments")
        if not isinstance(segments, list) or not segments:
            raise ApiError("invalid_request", "segments must be a non-empty array.", "segments")
        keys: set[str] = set()
        inputs = []
        for i, seg in enumerate(segments):
            if not isinstance(seg, dict) or not isinstance(seg.get("input"), dict):
                raise ApiError("invalid_request", "Each segment needs an input object.", f"segments[{i}]")
            key = seg.get("key")
            if not isinstance(key, str) or not JOB_KEY.match(key):
                raise ApiError("invalid_request", "A segment key is 1 to 128 of A-Z a-z 0-9 . _ -.", f"segments[{i}].key")
            if key in keys:
                raise ApiError("invalid_request", "Segment keys must be unique in a job.", f"segments[{i}].key")
            keys.add(key)
            inp = self._chat_without_nulls(seg["input"])
            if body["kind"] == "chat":
                # A job input has no model (§5.2.1); give the chat check one.
                self._prefixed(i, self._validate_chat, {**inp, "model": "-"})
            inputs.append(inp)
        options = body.get("options", {})
        if not isinstance(options, dict) or not all(
            isinstance(options.get(k, False), bool) for k in ("background", "wake")
        ):
            raise ApiError("invalid_request", "options must be an object; background and wake booleans.", "options")
        # outside_grant
        cap_id = body["capability"]
        render = next(
            (
                c
                for c in grant.manifest["capabilities"]
                if c["type"] == "long-render" and c["id"] in grant.capabilities and cap_id in c["constraints"]["for"]
            ),
            None,
        )
        if render is None:
            raise ApiError("outside_grant", "No long-render in this grant covers that capability.", "capability")
        # 05 §5.2.1: background only where the grant's long-render allows it.
        if options.get("background") and not render["constraints"].get("background"):
            raise ApiError("outside_grant", "This grant doesn't allow background jobs.", "options.background")
        # 05 §5.5: a wake-up needs the wake hook in the grant.
        if options.get("wake") and not grant.wake_on:
            raise ApiError("outside_grant", "This grant has no wake hook.", "options.wake")
        # 05 §5.4: a job over a size limit can never run as it is.
        if len(segments) > grant.limits["max_job_segments"]:
            raise ApiError(
                "outside_grant",
                "The job has more segments than this app may send.",
                "segments",
                oml={"limit": "max_job_segments"},
            )
        # 05 §5.4: max_job_hours, against the length the job-estimate control
        # sets. Provisional: with no estimate the stub accepts the job; the spec
        # doesn't say what a host does when it can't estimate a job's length.
        hours = st.job_estimate_hours
        if hours is not None and hours > grant.limits["max_job_hours"]:
            raise ApiError(
                "outside_grant",
                "The job would run longer than this app may run one job.",
                "segments",
                oml={"limit": "max_job_hours"},
            )
        found, model = self._resolve(grant, body.get("model", cap_id), {"chat", "vision"})
        if found != cap_id:
            raise ApiError("outside_grant", "That model is not bound to this capability.", "model")
        for i, inp in enumerate(inputs):
            self._prefixed(i, lambda b: self._chat_constraint(b, grant, cap_id), inp)
        model = self._require_model(grant, cap_id, model)
        # unsupported_parameter
        self._unknown(body, JOB_FIELDS, "")
        self._unknown(options, {"background", "wake"}, "options.")
        if body["kind"] != "chat":
            raise ApiError("unsupported_parameter", "This stub runs only chat jobs.", "kind")
        if "output" in body:
            raise ApiError("unsupported_parameter", "Chat jobs take no output options.", "output")
        for i, seg in enumerate(segments):
            self._unknown(seg, {"key", "input"}, f"segments[{i}].")
            for k in ("model", "stream"):
                if k in inputs[i]:
                    raise ApiError("unsupported_parameter", f"A job input has no {k}.", f"segments[{i}].input.{k}")
            self._prefixed(i, self._unsupported_chat, {**inputs[i], "model": "-"})
        # queue_full: max_queued_jobs (05 §5.4).
        with st.cond:
            active = [j for j in st.jobs.values() if j["app_id"] == grant.app_id and j["state"] in ("queued", "running")]
            if len(active) >= grant.limits["max_queued_jobs"]:
                raise ApiError("queue_full", "This app has as many jobs as it may queue.")
            job_id = f"job_{next(st.ids)}"
            job = {
                "id": job_id,
                "app_id": grant.app_id,
                "model": model,
                "title": body.get("title"),
                "state": "queued",
                "paused_reason": None,
                "cancelled_by": None,
                "created_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "ended_at": None,
                "segments": [
                    {"key": seg["key"], "state": "queued", "input": inputs[i], "result": None}
                    for i, seg in enumerate(segments)
                ],
                "events": [],
                "wake": bool(options.get("wake")),
            }
            st.jobs[job_id] = job
            if grant.limits["long_jobs_window"] == "ask":
                # 05 §5.4: accepted, then waiting for the person on the host.
                job["state"], job["paused_reason"] = "paused", "awaiting_approval"
                self._wake(job)
            elif self._host_reason(job) is not None:
                job["state"], job["paused_reason"], job["host_paused"] = "paused", self._host_reason(job), True
            accepted = self._job_json(job)
            if not st.job_hold:
                self._render(job, len(job["segments"]))
        self._send_json(202, accepted)

    @staticmethod
    def _job_json(job: dict[str, Any]) -> dict[str, Any]:
        done = sum(1 for s in job["segments"] if s["state"] == "done")
        total = len(job["segments"])
        out = {
            "id": job["id"],
            "state": job["state"],
            "created_at": job["created_at"],
            "ended_at": job["ended_at"],
            "progress": {"segments_total": total, "segments_done": done, "fraction": done / total},
            "estimate": Handler._estimate(job),
            "paused_reason": job["paused_reason"],
            "cancelled_by": job["cancelled_by"],
            "segments": [Handler._segment_json(job, s) for s in job["segments"]],
        }
        if job["title"] is not None:
            out["title"] = job["title"]
        if job.get("error") is not None:
            out["error"] = job["error"]
        return out

    @staticmethod
    def _segment_json(job: dict[str, Any], seg: dict[str, Any]) -> dict[str, Any]:
        out = {"key": seg["key"], "state": seg["state"]}
        if seg["state"] == "done":
            out["result"] = f"/oml/v0/jobs/{job['id']}/segments/{seg['key']}"
        return out

    def _render(self, job: dict[str, Any], n: int) -> None:
        """Run up to n queued segments to done. Call with state.cond held."""
        if job["state"] not in ("queued", "running"):
            return
        for seg in [s for s in job["segments"] if s["state"] == "queued"][:n]:
            words, finish, usage = self._echo(seg["input"])
            seg["result"] = {
                "id": f"chatcmpl-stub-{next(self.state.ids)}",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": job["model"],
                "choices": [{"index": 0, "message": {"role": "assistant", "content": " ".join(words)}, "finish_reason": finish}],
                "usage": usage,
            }
            seg["state"] = "done"
            job["events"].append(("segment", self._segment_json(job, seg)))
            progress = self._job_json(job)
            job["events"].append(("progress", {"progress": progress["progress"], "estimate": progress["estimate"]}))
        if all(s["state"] == "done" for s in job["segments"]):
            self._end_job(job, "completed", None)
        self.state.cond.notify_all()

    @staticmethod
    def _estimate(job: dict[str, Any]) -> dict[str, Any]:
        """The stub has no timings, so only a time the person chose is known."""
        start_at = job.get("start_at")
        if start_at is None or job["state"] != "paused":
            return {"start_ms": None, "finish_ms": None, "basis": None}
        return {"start_ms": max(0, int((start_at - time.monotonic()) * 1000)), "finish_ms": None, "basis": "rough"}

    def _host_reason(self, job: dict[str, Any]) -> str | None:
        """Why the host holds a job back now, from the conditions the controls
        set (05 §5.2.2, §5.4), or None. Provisional: a job waiting for a closed
        window is `paused`/`scheduled`, and a job already under way stops
        before its next segment when a condition starts."""
        st = self.state
        limits = st.grants[job["app_id"]].limits
        if st.host_busy:
            return "host_busy"
        if st.on_battery and not limits["run_on_battery"]:
            return "on_battery"
        if not st.window_open and limits["long_jobs_window"] not in ("any_time", "ask"):
            return "scheduled"
        return None

    def _reconcile(self, job: dict[str, Any]) -> None:
        """After a host condition changed: pause the job for it, change the
        reason, or let it go on. Call with state.cond held."""
        reason = self._host_reason(job)
        if (job["state"] in ("queued", "running") and reason is not None) or (
            job["state"] == "paused" and job.get("host_paused") and reason != job["paused_reason"]
        ):
            self._set_state(job, "queued", None)  # _set_state applies the host's reason, if any

    def _set_state(self, job: dict[str, Any], state: str, paused_reason: str | None) -> None:
        """Change a job's state and send a state event. A job set to queued is
        paused instead while the host holds it back. Call with state.cond held."""
        job["host_paused"] = False
        if state == "queued" and self._host_reason(job) is not None:
            state, paused_reason, job["host_paused"] = "paused", self._host_reason(job), True
        job["state"], job["paused_reason"] = state, paused_reason
        job["events"].append(("state", self._job_json(job)))
        if state == "queued" and not self.state.job_hold:
            self._render(job, len(job["segments"]))
        self.state.cond.notify_all()

    def _cancel_by(self, job: dict[str, Any], who: str) -> None:
        for seg in job["segments"]:
            if seg["state"] == "queued":
                seg["state"] = "skipped"
        self._end_job(job, "cancelled", who)
        self.state.cond.notify_all()

    def _user_action(self, job: dict[str, Any], action: Any) -> bool:
        """The job-user control: the user pauses, resumes or cancels on the host (§5.2.3)."""
        if action == "pause" and job["state"] in ("queued", "running"):
            self._set_state(job, "paused", "user")
        elif action == "resume" and job["state"] == "paused" and job["paused_reason"] == "user":
            self._set_state(job, "queued", None)
        elif action == "cancel" and job["state"] not in ("completed", "failed", "cancelled"):
            self._cancel_by(job, "user")
        else:
            return False
        return True

    def _approval(self, job: dict[str, Any], choice: Any, start_in_ms: Any = None) -> bool:
        """The job-approval control: the person answers an `ask` (05 §5.4)."""
        if job["state"] != "paused" or job["paused_reason"] != "awaiting_approval":
            return False
        if choice == "now":
            self._set_state(job, "queued", None)
        elif choice == "later" and isinstance(start_in_ms, int) and start_in_ms > 0:
            # 05 §5.4: the chosen time shows as estimate.start_ms.
            job["start_at"] = time.monotonic() + start_in_ms / 1000
            self._set_state(job, "paused", "scheduled")
        elif choice == "refuse":
            self._cancel_by(job, "user")
        else:
            return False
        return True

    def _end_job(self, job: dict[str, Any], state: str, cancelled_by: str | None) -> None:
        job["state"], job["paused_reason"], job["cancelled_by"] = state, None, cancelled_by
        job["ended_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        job["events"].append(("state", self._job_json(job)))
        self._wake(job)

    # --- the wake hook (spec/05-jobs-and-queue.md §5.5) -----------------------

    def _wake(self, job: dict[str, Any]) -> None:
        """A job that asked for a wake-up has ended or waits for approval. Call with
        state.cond held. Nothing while the app listens to the job's events; at most one
        per grant per minute, later ones joined into one sent when the minute is over."""
        st = self.state
        grant = st.grants[job["app_id"]]
        if not job.get("wake") or st.listening.get(job["id"], 0) > 0:
            return
        if job["app_id"] in st.wake_waiting:
            return  # joined into the one already waiting
        wait = st.wake_last.get(job["app_id"], -math.inf) + WAKE_MIN_GAP_S - time.monotonic()
        if wait <= 0:
            self._send_wake(grant)
            return
        st.wake_waiting.add(job["app_id"])

        def later() -> None:
            with st.cond:
                st.wake_waiting.discard(job["app_id"])
                self._send_wake(grant)

        timer = threading.Timer(wait, later)
        timer.daemon = True
        timer.start()

    def _send_wake(self, grant: Grant) -> None:
        """Record the wake-up the host would send, or why it refuses. Call with state.cond
        held. Nothing after the grant ends or the hook is off, or before a token is set."""
        st = self.state
        if grant.ended or not grant.wake_on or grant.wake_token is None:
            return
        url = grant.manifest["wake"]["url"]
        entry: dict[str, Any] = {"app_id": grant.app_id, "url": url}
        refused = self._wake_address_problem(url)
        if refused is not None:
            entry["refused"] = refused
        else:
            entry["body"] = {"oml_wake": 1, "token": grant.wake_token}
            st.wake_last[grant.app_id] = time.monotonic()
        st.wake_ups.append(entry)

    @staticmethod
    def _wake_address_problem(url: str) -> str | None:
        """05 §5.5: https only, and the host's addresses all public. The stub resolves
        a name itself; a fixture uses address literals, so a run needs no name lookup."""
        parts = urlsplit(url)
        if parts.scheme != "https" or not parts.hostname:
            return "not_https"
        try:
            addresses = [ipaddress.ip_address(parts.hostname)]
        except ValueError:
            try:
                infos = socket.getaddrinfo(parts.hostname, parts.port or 443, proto=socket.IPPROTO_TCP)
            except OSError:
                return "not_resolved"
            addresses = [ipaddress.ip_address(i[4][0].split("%")[0]) for i in infos]
        if not addresses or not all(a.is_global for a in addresses):
            return "address_not_public"
        return None

    def _set_wake_token(self, grant: Grant) -> None:
        body = self._json_body()
        if not grant.wake_on:
            raise ApiError("outside_grant", "This grant has no wake hook.", "wake")
        if not isinstance(body, dict) or set(body) != {"token"}:
            raise ApiError("invalid_request", "The body is {\"token\": \"...\"}.", "token")
        token = body["token"]
        if not isinstance(token, str) or not WAKE_TOKEN.match(token):
            raise ApiError("invalid_request", "A token is 22 to 128 of A-Z a-z 0-9 _ -.", "token")
        with self.state.cond:
            grant.wake_token = token
        self._send_empty(204)

    def _delete_wake_token(self, grant: Grant) -> None:
        self._read_body()
        if not grant.wake_on:
            raise ApiError("outside_grant", "This grant has no wake hook.", "wake")
        with self.state.cond:
            grant.wake_token = None
        self._send_empty(204)

    def _job(self, grant: Grant, job_id: str) -> dict[str, Any]:
        job = self.state.jobs.get(job_id)
        if job is None or job["app_id"] != grant.app_id:
            raise ApiError("job_not_found", "No such job for this app.")
        return job

    def _list_jobs(self, grant: Grant) -> None:
        with self.state.cond:
            jobs = [self._job_json(j) for j in self.state.jobs.values() if j["app_id"] == grant.app_id]
        self._send_json(200, {"jobs": jobs})

    def _get_job(self, grant: Grant, job_id: str) -> None:
        with self.state.cond:
            out = self._job_json(self._job(grant, job_id))
        self._send_json(200, out)

    def _delete_job(self, grant: Grant, job_id: str) -> None:
        with self.state.cond:
            self._job(grant, job_id)
            del self.state.jobs[job_id]
            self.state.cond.notify_all()
        self._send_empty(204)

    def _cancel_job(self, grant: Grant, job_id: str) -> None:
        self._read_body()
        with self.state.cond:
            job = self._job(grant, job_id)
            if job["state"] not in ("completed", "failed", "cancelled"):
                self._cancel_by(job, "app")
            out = self._job_json(job)
        self._send_json(200, out)

    def _segment_result(self, grant: Grant, job_id: str, key: str) -> None:
        with self.state.cond:
            job = self._job(grant, job_id)
            seg = next((s for s in job["segments"] if s["key"] == key), None)
            if seg is None or seg["state"] != "done":
                # 05 §5.2.4: only a done segment has a result.
                raise ApiError("job_not_found", "No result for that segment.")
            result = seg["result"]
        self._send_json(200, result)

    def _job_events(self, grant: Grant, job_id: str) -> None:
        st = self.state
        with st.cond:
            job = self._job(grant, job_id)
            sent = len(job["events"])
            first = self._job_json(job)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        self._write_chunk(b"event: state\ndata: " + json.dumps(first).encode() + b"\n\n")
        deadline = time.monotonic() + JOB_EVENT_WAIT_S
        ended = first["state"] in ("completed", "failed", "cancelled")
        with st.cond:
            # 05 §5.5: no wake-up for a job whose events the app is listening to.
            st.listening[job_id] = st.listening.get(job_id, 0) + 1
        try:
            self._stream_job_events(job, job_id, sent, ended, deadline)
        finally:
            with st.cond:
                st.listening[job_id] -= 1
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()

    def _stream_job_events(self, job: dict[str, Any], job_id: str, sent: int, ended: bool, deadline: float) -> None:
        st = self.state
        while not ended and time.monotonic() < deadline:
            with st.cond:
                if job_id not in st.jobs:
                    break
                if sent == len(job["events"]):
                    st.cond.wait(0.5)
                new = job["events"][sent:]
                sent += len(new)
            for name, data in new:
                self._write_chunk(f"event: {name}\ndata: ".encode() + json.dumps(data).encode() + b"\n\n")
                if name == "state" and data["state"] in ("completed", "failed", "cancelled"):
                    ended = True


class _ThreadingHTTPServer6(ThreadingHTTPServer):
    address_family = socket.AF_INET6


def make_server(fixture_path: str, port: int = 0, bind: str = "127.0.0.1", verbose: bool = False) -> ThreadingHTTPServer:
    if not _is_loopback(bind):
        raise SystemExit("the stub host binds only to 127.0.0.1 or ::1")
    with open(fixture_path, encoding="utf-8") as f:
        fixture = json.load(f)
    if fixture.get("format") != "oml-conformance-grants/0.1":
        raise SystemExit(f"{fixture_path}: not a grants fixture (format oml-conformance-grants/0.1)")
    handler = type("BoundHandler", (Handler,), {"state": State(fixture), "verbose": verbose})
    server_cls = _ThreadingHTTPServer6 if ":" in bind else ThreadingHTTPServer
    server = server_cls((bind, port), handler)
    server.daemon_threads = True
    return server


def start_in_thread(fixture_path: str, port: int = 0) -> tuple[ThreadingHTTPServer, threading.Thread]:
    server = make_server(fixture_path, port)
    thread = threading.Thread(target=server.serve_forever, name="oml-stub-host", daemon=True)
    thread.start()
    return server, thread


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="python -m stub_host", description=__doc__.split("\n\n")[0])
    p.add_argument("--test-mode", action="store_true", help="required: confirms this runs only for testing")
    p.add_argument("--grants", required=True, help="grants fixture file")
    p.add_argument("--port", type=int, default=8765)
    p.add_argument("--bind", default="127.0.0.1", help="127.0.0.1 (default) or ::1")
    p.add_argument("--verbose", action="store_true")
    args = p.parse_args(argv)
    if not args.test_mode:
        p.error("the stub host runs only in test mode; pass --test-mode")
    server = make_server(args.grants, args.port, args.bind, args.verbose)
    host, port = server.server_address[:2]
    shown = f"[{host}]" if ":" in host else host
    print(f"stub host (test mode, not an OML implementation) listening on http://{shown}:{port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0
