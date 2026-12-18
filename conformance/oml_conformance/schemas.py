"""Loads schemas/manifest.schema.json and schemas/openapi.yaml.

OpenAPI 3.1 schemas are JSON Schema 2020-12, so component schemas are
validated with jsonschema's 2020-12 validator. The OpenAPI document is
registered under a base URI next to the manifest schema's `$id`, so that its
relative reference `manifest.schema.json` resolves to the manifest schema.
"""

from __future__ import annotations

import json
from datetime import datetime
from functools import lru_cache
from pathlib import Path
from typing import Any

import yaml
from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

REPO_ROOT = Path(__file__).resolve().parents[2]
SCHEMAS_DIR = REPO_ROOT / "schemas"
SPEC_DIR = REPO_ROOT / "spec"
MANIFEST_SCHEMA_PATH = SCHEMAS_DIR / "manifest.schema.json"
OPENAPI_PATH = SCHEMAS_DIR / "openapi.yaml"


def _rfc3339(value: object) -> bool:
    if not isinstance(value, str):
        return True
    # RFC 3339 needs a full date, a time and an offset.
    if "T" not in value.upper() or len(value) < 20:
        return False
    try:
        parsed = datetime.fromisoformat(value.replace("z", "Z"))
    except ValueError:
        return False
    return parsed.tzinfo is not None


FORMAT_CHECKER = FormatChecker(formats=())
FORMAT_CHECKER.checks("date-time")(_rfc3339)


@lru_cache(maxsize=1)
def manifest_schema() -> dict[str, Any]:
    return json.loads(MANIFEST_SCHEMA_PATH.read_text(encoding="utf-8"))


@lru_cache(maxsize=1)
def openapi() -> dict[str, Any]:
    return yaml.safe_load(OPENAPI_PATH.read_text(encoding="utf-8"))


def openapi_base_uri() -> str:
    manifest_id = manifest_schema()["$id"]
    return manifest_id.rsplit("/", 1)[0] + "/openapi.yaml"


@lru_cache(maxsize=1)
def registry() -> Registry:
    return Registry().with_resources(
        [
            (manifest_schema()["$id"], DRAFT202012.create_resource(manifest_schema())),
            (openapi_base_uri(), DRAFT202012.create_resource(openapi())),
        ]
    )


@lru_cache(maxsize=None)
def component_validator(name: str) -> Draft202012Validator:
    """A validator for `#/components/schemas/<name>` in openapi.yaml."""
    if name not in openapi()["components"]["schemas"]:
        raise KeyError(f"openapi.yaml has no component schema {name!r}")
    schema = {"$ref": f"{openapi_base_uri()}#/components/schemas/{name}"}
    return Draft202012Validator(schema, registry=registry(), format_checker=FORMAT_CHECKER)


def pointer_validator(pointer: str) -> Draft202012Validator:
    """A validator for any JSON pointer into openapi.yaml, for example a response schema."""
    schema = {"$ref": f"{openapi_base_uri()}#{pointer}"}
    return Draft202012Validator(schema, registry=registry(), format_checker=FORMAT_CHECKER)


def response_schema_pointer(path: str, method: str, status: str, media: str = "application/json") -> str:
    escaped = path.replace("~", "~0").replace("/", "~1")
    return f"/paths/{escaped}/{method.lower()}/responses/{status}/content/{media.replace('/', '~1')}/schema"


@lru_cache(maxsize=1)
def manifest_validator() -> Draft202012Validator:
    return Draft202012Validator(manifest_schema(), registry=registry(), format_checker=FORMAT_CHECKER)


def errors_of(validator: Draft202012Validator, instance: Any) -> list[str]:
    """Readable validation errors, empty if the instance is valid."""
    out = []
    for err in sorted(validator.iter_errors(instance), key=lambda e: list(e.absolute_path)):
        where = "/".join(str(p) for p in err.absolute_path) or "(root)"
        out.append(f"{where}: {err.message}")
    return out


def assert_valid_component(name: str, instance: Any) -> None:
    errs = errors_of(component_validator(name), instance)
    assert not errs, f"response does not match openapi.yaml component {name}:\n  " + "\n  ".join(errs)


def assert_valid_response(path: str, method: str, status: str, instance: Any) -> None:
    pointer = response_schema_pointer(path, method, status)
    errs = errors_of(pointer_validator(pointer), instance)
    assert not errs, f"response does not match openapi.yaml {method.upper()} {path} {status}:\n  " + "\n  ".join(
        errs
    )
