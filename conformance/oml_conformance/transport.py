"""How the suite reaches a host.

The real OML transport is one HTTP/1.1 exchange per bidirectional QUIC
stream on an iroh connection, where the connection's authenticated app
endpoint id selects the grant (spec/02-transport.md §2.6). This suite does
not speak iroh yet. It sends every request through a `Transport`, which
carries one HTTP/1.1 exchange on behalf of one app endpoint id.

This module ships one implementation, `LoopbackTestTransport`: plain HTTP
on a loopback address, with the app's endpoint id in the test-only header
`OML-Test-App`. It is for testing only and is not part of the protocol. See
conformance/README.md, "The loopback test binding".
"""

from __future__ import annotations

import http.client
import ipaddress
import socket
from abc import ABC, abstractmethod
from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from urllib.parse import urlsplit

TEST_APP_HEADER = "OML-Test-App"


class NoResponse(Exception):
    """The host closed the exchange without writing a response.

    The spec asks a host to close connections from endpoint ids it does not
    serve "at once, without an answer" (spec/02-transport.md §2.6). Every
    transport MUST report that case with this exception, not as a status.
    """


@dataclass(frozen=True)
class Request:
    method: str
    path: str
    headers: Mapping[str, str] = field(default_factory=dict)
    body: bytes = b""


class Response(ABC):
    """One HTTP/1.1 response. The body can be read whole or line by line."""

    status: int
    headers: dict[str, str]  # names in lower case

    @abstractmethod
    def read(self) -> bytes:
        """Read the rest of the body and close."""

    @abstractmethod
    def iter_lines(self) -> Iterator[bytes]:
        """Yield body lines as they arrive, without line endings, then close."""

    @abstractmethod
    def close(self) -> None:
        """Close the exchange. Closing early is how a request is cancelled."""

    def header(self, name: str) -> str | None:
        return self.headers.get(name.lower())


class Transport(ABC):
    """Carries one HTTP/1.1 exchange for one app endpoint id.

    An implementation for the real protocol (an iroh adapter) opens a
    bidirectional QUIC stream on a connection authenticated with the key
    whose public half is `app_id`, writes the request message and reads the
    response from the same stream. See conformance/README.md.
    """

    name: str

    @abstractmethod
    def open(self, app_id: str | None, request: Request, timeout: float) -> Response:
        """Send `request` as the app `app_id` and return the response.

        `app_id` is a 64-character lowercase hex endpoint id. `None` means
        "no app identity", which only some binding-level tests use.
        Raises `NoResponse` if the host closed without answering.
        """

    def close(self) -> None:
        """Release anything held across requests (connections, keys)."""


def _is_loopback(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


class _HttpClientResponse(Response):
    def __init__(self, conn: http.client.HTTPConnection, resp: http.client.HTTPResponse):
        self._conn = conn
        self._resp = resp
        self.status = resp.status
        self.headers = {k.lower(): v for k, v in resp.getheaders()}

    def read(self) -> bytes:
        try:
            return self._resp.read()
        finally:
            self.close()

    def iter_lines(self) -> Iterator[bytes]:
        try:
            while True:
                line = self._resp.readline()
                if not line:
                    return
                yield line.rstrip(b"\r\n")
        finally:
            self.close()

    def close(self) -> None:
        try:
            self._resp.close()
        finally:
            self._conn.close()


class LoopbackTestTransport(Transport):
    """Plain HTTP/1.1 on a loopback address. FOR TESTING ONLY.

    - The app's endpoint id goes in the `OML-Test-App` header.
    - One TCP connection carries one exchange (`Connection: close`), as one
      QUIC stream does in the real transport.
    - Closing the connection cancels the request.
    - `Host` is the loopback authority of the host URL, not the host's
      endpoint id as spec/02-transport.md §2.6 requires on the real transport.

    It refuses any host URL that is not plain `http` on a loopback address.
    """

    name = "loopback"

    def __init__(self, host_url: str):
        parts = urlsplit(host_url)
        if parts.scheme != "http":
            raise ValueError(f"loopback test binding needs an http:// URL, got {host_url!r}")
        if parts.hostname is None or not _is_loopback(parts.hostname):
            raise ValueError(
                f"loopback test binding refuses non-loopback host {parts.hostname!r}; "
                "it must never be used across a network"
            )
        if parts.path not in ("", "/"):
            raise ValueError("host URL must not have a path")
        self.hostname = parts.hostname
        self.port = parts.port or 80
        host_for_header = f"[{self.hostname}]" if ":" in self.hostname else self.hostname
        self.authority = f"{host_for_header}:{self.port}"

    def open(self, app_id: str | None, request: Request, timeout: float) -> Response:
        return self.open_raw(request, app_id=app_id, timeout=timeout)

    def open_raw(
        self,
        request: Request,
        *,
        app_id: str | None,
        timeout: float,
        host_header: str | None = None,
    ) -> Response:
        """Like `open`, but lets binding tests send an unusual `Host` header."""
        conn = http.client.HTTPConnection(self.hostname, self.port, timeout=timeout)
        headers = {k: v for k, v in request.headers.items()}
        headers["Host"] = host_header if host_header is not None else self.authority
        headers["Connection"] = "close"
        if app_id is not None:
            headers[TEST_APP_HEADER] = app_id
        if request.body or request.method in ("POST", "PUT", "PATCH"):
            headers["Content-Length"] = str(len(request.body))
        try:
            conn.putrequest(request.method, request.path, skip_host=True, skip_accept_encoding=True)
            for k, v in headers.items():
                conn.putheader(k, v)
            conn.endheaders(request.body if request.body else None)
            resp = conn.getresponse()
        except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError) as exc:
            conn.close()
            raise NoResponse(str(exc)) from exc
        except socket.timeout:
            conn.close()
            raise
        return _HttpClientResponse(conn, resp)


TRANSPORTS = {"loopback": LoopbackTestTransport}


def make_transport(name: str, host_url: str) -> Transport:
    try:
        cls = TRANSPORTS[name]
    except KeyError:
        raise ValueError(f"unknown transport {name!r}; known: {sorted(TRANSPORTS)}") from None
    return cls(host_url)
