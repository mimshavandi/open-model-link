"""Manifest checks against schemas/manifest.schema.json and spec/03-manifest.md §3.1."""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

from oml_conformance.manifest_rules import manifest_problems, parse_i_json, rule_problems
from oml_conformance.schemas import SPEC_DIR, errors_of, manifest_validator

FIXTURES = Path(__file__).resolve().parents[2] / "fixtures" / "manifests"
VALID = sorted((FIXTURES / "valid").glob("*.json"))
INVALID_CASES = json.loads((FIXTURES / "invalid" / "cases.json").read_text(encoding="utf-8"))
INVALID = sorted(p for p in (FIXTURES / "invalid").glob("*.json") if p.name != "cases.json")


def test_schema_is_valid_2020_12():
    manifest_validator().check_schema(manifest_validator().schema)


@pytest.mark.parametrize("path", VALID, ids=lambda p: p.name)
def test_valid_manifest(path: Path):
    problems = manifest_problems(path.read_text(encoding="utf-8"))
    assert problems == [], f"{path.name} should be valid:\n  " + "\n  ".join(problems)


def test_every_invalid_fixture_is_described():
    assert sorted(p.name for p in INVALID) == sorted(INVALID_CASES), "invalid/cases.json and the files differ"


@pytest.mark.parametrize("path", INVALID, ids=lambda p: p.name)
def test_invalid_manifest(path: Path):
    case = INVALID_CASES[path.name]
    problems = manifest_problems(path.read_text(encoding="utf-8"))
    assert problems, f"{path.name} should be rejected ({case['why']})"
    first = problems[0]
    if case["rule"] == "schema":
        assert first.startswith("schema:"), f"{path.name}: expected a schema error, got {problems}"
    elif case["rule"] == "i-json":
        assert first.startswith("not I-JSON"), f"{path.name}: expected an I-JSON error, got {problems}"
    else:
        assert case["rule"] == "rule"
        assert not first.startswith(("schema:", "not I-JSON")), (
            f"{path.name}: expected a §3.1 rule error (one the schema can't express), got {problems}"
        )


def _spec_json_blocks(name: str) -> list[str]:
    text = (SPEC_DIR / name).read_text(encoding="utf-8")
    return re.findall(r"```json\n(.*?)```", text, flags=re.S)


def test_spec_manifest_example_is_valid():
    """The example manifest in spec/03-manifest.md §3.1 passes every check."""
    blocks = [b for b in _spec_json_blocks("03-manifest.md") if '"oml"' in b]
    assert blocks, "no manifest example found in spec/03-manifest.md"
    for block in blocks:
        assert manifest_problems(block) == []


def test_schema_alone_misses_the_section_3_1_rules():
    """Documents why rule_problems exists: these pass the schema but break §3.1."""
    for name in ("duplicate-capability-id.json", "long-render-unknown-target.json", "long-render-targets-long-render.json"):
        manifest = parse_i_json((FIXTURES / "invalid" / name).read_text(encoding="utf-8"))
        assert errors_of(manifest_validator(), manifest) == [], name
        assert rule_problems(manifest), name


def test_unknown_type_rule_depends_on_known_types():
    """§3.2: a required unknown type is invalid only for a host that doesn't know the type."""
    manifest = parse_i_json((FIXTURES / "invalid" / "required-unknown-type.json").read_text(encoding="utf-8"))
    assert rule_problems(manifest)
    known = frozenset({"chat", "x-example-smell"})
    assert rule_problems(manifest, known_types=known) == []
