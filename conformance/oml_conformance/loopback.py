"""The one rule for which addresses the loopback test binding may use.

Only the loopback IP literals 127.0.0.1 and ::1 are accepted. Host names,
`localhost` included, are refused: a name can resolve to another address.
"""

from __future__ import annotations

from urllib.parse import urlsplit

LOOPBACK_LITERALS = frozenset({"127.0.0.1", "::1"})


def is_loopback_literal(host: str | None) -> bool:
    return host in LOOPBACK_LITERALS


def parse_loopback_url(url: str, what: str) -> tuple[str, int]:
    """Return (host, port) of a plain http URL on 127.0.0.1 or ::1, or raise ValueError."""
    parts = urlsplit(url)
    if parts.scheme != "http":
        raise ValueError(f"{what} needs an http:// URL, got {url!r}")
    if not is_loopback_literal(parts.hostname):
        raise ValueError(
            f"{what} refuses host {parts.hostname!r}: only 127.0.0.1 and [::1] are accepted, "
            "and it must never be used across a network"
        )
    if parts.path not in ("", "/") or parts.query or parts.fragment:
        raise ValueError(f"{what}: the URL must not have a path, query or fragment")
    try:
        port = parts.port
    except ValueError:
        raise ValueError(f"{what}: bad port in {url!r}") from None
    if port is None:
        raise ValueError(f"{what}: the URL needs an explicit port")
    return parts.hostname, port


def authority(host: str, port: int) -> str:
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
