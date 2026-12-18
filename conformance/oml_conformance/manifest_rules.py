"""Manifest checks: the JSON Schema plus the rules in spec/03-manifest.md §3.1
that the schema can't express.

A host MUST reject with `manifest_invalid` a manifest that
- does not validate against the schema, or is not I-JSON;
- uses the same capability `id` twice;
- has a `long-render` whose `for` names an id not in the manifest, or names
  another `long-render`;
- marks as `required` a capability of a type the host does not know (§3.2).
"""

from __future__ import annotations

import json
from typing import Any

from .schemas import errors_of, manifest_validator

V01_TYPES = frozenset(
    {
        "chat",
        "vision",
        "embeddings",
        "speech-to-text",
        "text-to-speech",
        "voice-clone",
        "image",
        "music",
        "long-render",
    }
)

I_JSON_MAX_INT = 2**53 - 1


class DuplicateMember(ValueError):
    pass


def _no_duplicates(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    seen: dict[str, Any] = {}
    for key, value in pairs:
        if key in seen:
            raise DuplicateMember(f"duplicate member name {key!r}")
        seen[key] = value
    return seen


def parse_i_json(text: str) -> Any:
    """Parse JSON text, refusing what RFC 7493 (I-JSON) forbids.

    Raises ValueError for duplicate member names, lone surrogates, integers
    beyond ±(2**53 - 1), and NaN or infinity.
    """

    def bad_constant(name: str) -> Any:
        raise ValueError(f"{name} is not JSON")

    value = json.loads(text, object_pairs_hook=_no_duplicates, parse_constant=bad_constant)
    _check_i_json_values(value)
    return value


def _check_i_json_values(value: Any, where: str = "(root)") -> None:
    if isinstance(value, bool) or value is None:
        return
    if isinstance(value, int):
        if abs(value) > I_JSON_MAX_INT:
            raise ValueError(f"{where}: integer outside the I-JSON range")
    elif isinstance(value, float):
        if value != value or value in (float("inf"), float("-inf")):
            raise ValueError(f"{where}: not a finite number")
    elif isinstance(value, str):
        _check_string(value, where)
    elif isinstance(value, list):
        for i, item in enumerate(value):
            _check_i_json_values(item, f"{where}/{i}")
    elif isinstance(value, dict):
        for key, item in value.items():
            _check_string(key, f"{where} (member name)")
            _check_i_json_values(item, f"{where}/{key}")


def _check_string(value: str, where: str) -> None:
    if any(0xD800 <= ord(ch) <= 0xDFFF for ch in value):
        raise ValueError(f"{where}: lone surrogate")


def rule_problems(manifest: dict[str, Any], known_types: frozenset[str] = V01_TYPES) -> list[str]:
    """Problems with the §3.1 rules that the schema can't express.

    Assumes the manifest already validates against the schema.
    `known_types` is the set of capability types the host knows; the default
    is the v0.1 taxonomy (§3.2).
    """
    problems: list[str] = []
    caps = manifest.get("capabilities", [])
    ids = [c["id"] for c in caps]
    seen: set[str] = set()
    for cap_id in ids:
        if cap_id in seen:
            problems.append(f"capability id {cap_id!r} is used more than once")
        seen.add(cap_id)
    by_id = {c["id"]: c for c in caps}
    for cap in caps:
        if cap["type"] == "long-render":
            for target in cap.get("constraints", {}).get("for", []):
                if target not in by_id:
                    problems.append(f"long-render {cap['id']!r} names {target!r}, which is not in the manifest")
                elif by_id[target]["type"] == "long-render":
                    problems.append(f"long-render {cap['id']!r} names another long-render, {target!r}")
        if cap.get("required", False) and cap["type"] not in known_types:
            problems.append(f"capability {cap['id']!r} is required but its type {cap['type']!r} is not known")
    return problems


def manifest_problems(text: str, known_types: frozenset[str] = V01_TYPES) -> list[str]:
    """Every reason a host would reject this manifest text with `manifest_invalid`."""
    try:
        manifest = parse_i_json(text)
    except ValueError as exc:
        return [f"not I-JSON: {exc}"]
    schema_errors = errors_of(manifest_validator(), manifest)
    if schema_errors:
        return [f"schema: {e}" for e in schema_errors]
    return rule_problems(manifest, known_types)
