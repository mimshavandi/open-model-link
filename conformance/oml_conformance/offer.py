"""The pairing offer URI (spec/01-pairing.md §1.2), enough to check the offer test vectors
independently of the Rust implementation."""

from __future__ import annotations

import base64
import ipaddress
import re
from typing import Any
from urllib.parse import unquote_to_bytes

PREFIX = "oml:pair?"
_SINGLE = ("v", "h", "s", "e", "r", "n")
_PERCENT = re.compile(r"%(?![0-9A-Fa-f]{2})")


class OfferError(ValueError):
    pass


def _decode(raw: str, key: str) -> str:
    if _PERCENT.search(raw):
        raise OfferError(f"{key}: bad percent-encoding")
    try:
        return unquote_to_bytes(raw).decode("utf-8")
    except UnicodeDecodeError as exc:
        raise OfferError(f"{key}: not UTF-8") from exc


def _addr(text: str) -> str:
    host, sep, port = text.rpartition(":")
    if not sep or not port.isascii() or not port.isdigit() or int(port) > 65535:
        raise OfferError("a: not ip:port")
    try:
        if host.startswith("[") and host.endswith("]"):
            return f"[{ipaddress.IPv6Address(host[1:-1])}]:{int(port)}"
        return f"{ipaddress.IPv4Address(host)}:{int(port)}"
    except ValueError as exc:
        raise OfferError("a: not an IP literal") from exc


def parse(text: str) -> dict[str, Any]:
    """Parse offer text into the fields the vectors list. Raises OfferError."""
    if not text.startswith(PREFIX):
        raise OfferError("not a pairing offer")
    single: dict[str, str] = {}
    addrs: list[str] = []
    for pair in text[len(PREFIX) :].split("&"):
        if not pair:
            continue
        key, _, raw = pair.partition("=")
        if key == "a":
            addrs.append(_addr(_decode(raw, key)))
        elif key in _SINGLE:
            if key in single:
                raise OfferError(f"{key} appears more than once")
            single[key] = _decode(raw, key)
    for key in ("v", "h", "s", "e"):
        if key not in single:
            raise OfferError(f"no {key}")
    if single["v"] != "0.1":
        raise OfferError("unsupported version")
    if not re.fullmatch(r"[0-9a-f]{64}", single["h"]):
        raise OfferError("h: not 64 lowercase hex characters")
    secret = single["s"]
    if not re.fullmatch(r"[A-Za-z0-9_-]{22}", secret) or base64.urlsafe_b64encode(
        base64.urlsafe_b64decode(secret + "==")
    ).rstrip(b"=") != secret.encode("ascii"):
        raise OfferError("s: not 16 bytes of base64url without padding")
    if not re.fullmatch(r"[0-9]+", single["e"]):
        raise OfferError("e: not a Unix time")
    name = single.get("n")
    if name is not None and len(name) > 64:
        raise OfferError("n: longer than 64 characters")
    return {
        "host_id": single["h"],
        "secret": secret,
        "expires_at": int(single["e"]),
        "addrs": addrs,
        "relay": single.get("r"),
        "name": name,
    }
