"""schemas/openapi.yaml parses, its schemas are sound, and examples validate."""

from __future__ import annotations

import json
import re
from typing import Any

import pytest
from jsonschema import Draft202012Validator

from oml_conformance.client import ERROR_STATUS
from oml_conformance.schemas import (
    SPEC_DIR,
    assert_valid_component,
    assert_valid_response,
    errors_of,
    openapi,
    openapi_base_uri,
    pointer_validator,
    registry,
)

HTTP_METHODS = {"get", "put", "post", "delete", "patch", "head", "options", "trace"}


def test_parses_as_openapi_3_1():
    doc = openapi()
    assert str(doc["openapi"]).startswith("3.1."), doc["openapi"]
    assert doc["info"]["license"]["identifier"] == "Apache-2.0"
    assert doc["paths"], "no paths"


@pytest.mark.parametrize("name", sorted(openapi()["components"]["schemas"]))
def test_component_schema_is_valid_2020_12(name: str):
    Draft202012Validator.check_schema(openapi()["components"]["schemas"][name])


def _walk(node: Any, pointer: str = ""):
    yield pointer, node
    if isinstance(node, dict):
        for k, v in node.items():
            yield from _walk(v, f"{pointer}/{str(k).replace('~', '~0').replace('/', '~1')}")
    elif isinstance(node, list):
        for i, v in enumerate(node):
            yield from _walk(v, f"{pointer}/{i}")


def _refs() -> list[tuple[str, str]]:
    return [
        (ptr, node["$ref"])
        for ptr, node in _walk(openapi())
        if isinstance(node, dict) and isinstance(node.get("$ref"), str)
    ]


@pytest.mark.parametrize("where,ref", _refs(), ids=lambda v: v if isinstance(v, str) and v.startswith("#") else None)
def test_ref_resolves(where: str, ref: str):
    resolver = registry().resolver(base_uri=openapi_base_uri())
    resolver.lookup(ref)  # raises if it doesn't resolve


def _operations():
    for path, item in openapi()["paths"].items():
        for method, op in item.items():
            if method in HTTP_METHODS:
                yield path, method, op


def test_every_operation_has_an_operation_id_and_error_response():
    ids = []
    for path, method, op in _operations():
        assert op.get("operationId"), f"{method.upper()} {path} has no operationId"
        ids.append(op["operationId"])
        codes = set(op["responses"])
        assert codes & {"default", "400", "401", "403", "404"}, f"{method.upper()} {path} declares no error response"
    assert len(ids) == len(set(ids)), "duplicate operationId"


def _schema_examples():
    """(pointer of a schema, example) for every `examples`/`example` on a schema object."""
    out = []
    for ptr, node in _walk(openapi()):
        if not isinstance(node, dict):
            continue
        is_schema = ptr.startswith("/components/schemas/") or ptr.endswith("/schema") or "/schema/" in ptr
        if not is_schema:
            continue
        if isinstance(node.get("examples"), list):
            out += [(ptr, ex) for ex in node["examples"]]
        if "example" in node:
            out.append((ptr, node["example"]))
    return out


def test_has_schema_examples():
    assert _schema_examples(), "openapi.yaml has no schema examples to check"


@pytest.mark.parametrize("pointer,example", _schema_examples(), ids=lambda v: v if isinstance(v, str) else None)
def test_schema_example_validates(pointer: str, example: Any):
    errs = errors_of(pointer_validator(pointer), example)
    assert not errs, f"example at {pointer} does not validate:\n  " + "\n  ".join(errs)


def _media_examples():
    """Examples on media type objects (content: application/json: example/examples)."""
    out = []
    for ptr, node in _walk(openapi()):
        if isinstance(node, dict) and "schema" in node and ("example" in node or "examples" in node):
            if "example" in node:
                out.append((ptr + "/schema", node["example"]))
            for ex in (node.get("examples") or {}).values():
                if isinstance(ex, dict) and "value" in ex:
                    out.append((ptr + "/schema", ex["value"]))
    return out


@pytest.mark.parametrize("pointer,example", _media_examples() or [pytest.param(None, None, marks=pytest.mark.skip(reason="openapi.yaml has no media type examples yet"))])
def test_media_example_validates(pointer: str, example: Any):
    errs = errors_of(pointer_validator(pointer), example)
    assert not errs, f"example at {pointer} does not validate:\n  " + "\n  ".join(errs)


# --- JSON examples in the spec text, against the matching schema --------------


def _spec_blocks(name: str) -> list[Any]:
    text = (SPEC_DIR / name).read_text(encoding="utf-8")
    return [json.loads(b) for b in re.findall(r"```json\n(.*?)```", text, flags=re.S)]


def _find(name: str, keys: set[str]) -> Any:
    for block in _spec_blocks(name):
        if isinstance(block, dict) and keys <= set(block):
            return block
    raise AssertionError(f"no JSON example with keys {sorted(keys)} in spec/{name}")


def test_spec_capabilities_example():
    """spec/04-api.md §4.2 example matches GET /oml/v0/capabilities."""
    assert_valid_response("/oml/v0/capabilities", "get", "200", _find("04-api.md", {"capabilities"}))


def test_spec_error_example():
    """spec/04-api.md §4.9 example matches ErrorResponse."""
    assert_valid_component("ErrorResponse", _find("04-api.md", {"error"}))


def test_spec_host_info_example():
    """spec/04-api.md §4.3 example matches HostInfo."""
    assert_valid_component("HostInfo", _find("04-api.md", {"versions", "features"}))


def test_spec_job_request_example():
    """spec/05-jobs-and-queue.md §5.2.1 example matches JobRequest."""
    assert_valid_component("JobRequest", _find("05-jobs-and-queue.md", {"capability", "kind", "segments"}))


def test_spec_job_example():
    """spec/05-jobs-and-queue.md §5.2.2 example matches Job."""
    assert_valid_component("Job", _find("05-jobs-and-queue.md", {"id", "state", "progress"}))


def test_spec_queue_example():
    """spec/05-jobs-and-queue.md §5.3 example matches QueueState."""
    assert_valid_component("QueueState", _find("05-jobs-and-queue.md", {"items", "host_state"}))


def test_every_openapi_path_is_in_the_api_table():
    """Every path in openapi.yaml is in the method and path table of spec/04-api.md §4.1."""
    text = (SPEC_DIR / "04-api.md").read_text(encoding="utf-8")
    table = text.split("| Method and path |", 1)[1].split("\n\n", 1)[0]
    tokens = set(re.findall(r"(/[A-Za-z0-9_{}./-]+)", table))
    prefixes = {t[: -len("/...")] for t in tokens if t.endswith("/...")}
    missing = [
        path
        for path in openapi()["paths"]
        if path not in tokens and not any(path.startswith(p + "/") for p in prefixes)
    ]
    assert missing == [], f"paths not in the spec/04-api.md §4.1 table: {missing}"


def test_spec_wake_examples():
    """spec/05-jobs-and-queue.md §5.5 examples match WakeToken and WakeUp."""
    assert_valid_component("WakeToken", _find("05-jobs-and-queue.md", {"token"}))
    assert_valid_component("WakeUp", _find("05-jobs-and-queue.md", {"oml_wake", "token"}))


def test_spec_client_grant_example():
    """spec/09-compatibility-profile.md §9.5 example matches ClientGrant."""
    assert_valid_component("ClientGrant", _find("09-compatibility-profile.md", {"grant_id", "client"}))


def test_spec_compat_pair_examples():
    """spec/09-compatibility-profile.md §9.4.2 examples match the pairing schemas."""
    assert_valid_component("CompatPairRequest", _find("09-compatibility-profile.md", {"name", "capabilities"}))
    assert_valid_component("CompatPairStarted", _find("09-compatibility-profile.md", {"pairing_id", "user_code"}))


def test_spec_compat_pair_state_table():
    """spec/09-compatibility-profile.md §9.4.2 poll answers match CompatPairState."""
    text = (SPEC_DIR / "09-compatibility-profile.md").read_text(encoding="utf-8")
    rows = re.findall(r"^\s*\| [a-z]+ \| `(\{.*\})` \|$", text, flags=re.M)
    assert len(rows) == 4, rows
    for row in rows:
        body = json.loads(row.replace("omlk_…", "omlk_" + "A" * 43))
        assert_valid_component("CompatPairState", body)


def _error_table() -> dict[str, int]:
    text = (SPEC_DIR / "04-api.md").read_text(encoding="utf-8")
    section = text.split("## 4.9 Errors", 1)[1]
    rows = re.findall(r"^\| `([a-z_]+)` \| (\d{3}) \|", section, flags=re.M)
    return {t: int(s) for t, s in rows}


def test_error_types_match_spec_table():
    """ErrorBody.type in openapi.yaml lists exactly the types in spec/04-api.md §4.9."""
    table = _error_table()
    assert table, "could not read the error table in spec/04-api.md §4.9"
    enum = openapi()["components"]["schemas"]["ErrorBody"]["properties"]["type"]["enum"]
    assert sorted(enum) == sorted(table)


def test_suite_status_map_matches_spec_table():
    assert ERROR_STATUS == _error_table()
