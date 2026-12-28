"""The grants fixture: grants the host under test loads at start in test mode.

Pairing can't run over the loopback test binding, so the host is started with
grants already approved. The format is described in conformance/README.md,
"The grants fixture", and checked by grants.schema.json next to this file.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator

from .manifest_rules import rule_problems
from .schemas import errors_of, manifest_validator, registry

FORMAT = "oml-conformance-grants/0.1"
GRANTS_SCHEMA_PATH = Path(__file__).with_name("grants.schema.json")
ROLES = ("primary", "other", "revoke-self", "revoke-user")


@dataclass(frozen=True)
class GrantFixture:
    role: str
    app_id: str
    manifest: dict[str, Any]
    capabilities: dict[str, list[str]]  # approved capability id -> bound model ids
    limits: dict[str, Any]
    expires_at: str | None

    def manifest_capability(self, cap_id: str) -> dict[str, Any]:
        for cap in self.manifest["capabilities"]:
            if cap["id"] == cap_id:
                return cap
        raise KeyError(cap_id)

    def cap_type(self, cap_id: str) -> str:
        return self.manifest_capability(cap_id)["type"]

    def bound(self, cap_type: str) -> list[str]:
        """Approved capability ids of this type with at least one bound model."""
        return [c for c, models in self.capabilities.items() if models and self.cap_type(c) == cap_type]

    def unbound(self, cap_type: str) -> list[str]:
        """Approved capability ids of this type with no model bound."""
        return [c for c, models in self.capabilities.items() if not models and self.cap_type(c) == cap_type]

    def refused(self, cap_type: str | None = None) -> list[str]:
        """Capability ids in the manifest that are not in the grant."""
        return [
            c["id"]
            for c in self.manifest["capabilities"]
            if c["id"] not in self.capabilities and (cap_type is None or c["type"] == cap_type)
        ]

    def manifest_types(self) -> set[str]:
        return {c["type"] for c in self.manifest["capabilities"]}

    def all_models(self) -> set[str]:
        return {m for models in self.capabilities.values() for m in models}


@dataclass(frozen=True)
class Fixture:
    path: Path
    grants: dict[str, GrantFixture]
    no_grant_app_id: str

    def __getitem__(self, role: str) -> GrantFixture:
        return self.grants[role]

    def has(self, role: str) -> bool:
        return role in self.grants


def grants_schema_validator() -> Draft202012Validator:
    schema = json.loads(GRANTS_SCHEMA_PATH.read_text(encoding="utf-8"))
    return Draft202012Validator(schema, registry=registry())


def fixture_problems(data: Any) -> list[str]:
    """Every problem with a grants fixture, empty if it is usable."""
    problems = [f"format: {e}" for e in errors_of(grants_schema_validator(), data)]
    if problems:
        return problems
    app_ids = [g["app_id"] for g in data["grants"].values()] + [data["no_grant_app_id"]]
    if len(set(app_ids)) != len(app_ids):
        problems.append("every grant and no_grant_app_id must use a different app endpoint id")
    for role, g in data["grants"].items():
        for e in errors_of(manifest_validator(), g["manifest"]):
            problems.append(f"{role}: manifest: {e}")
        if problems:
            continue
        for p in rule_problems(g["manifest"]):
            problems.append(f"{role}: manifest: {p}")
        manifest_ids = {c["id"] for c in g["manifest"]["capabilities"]}
        for cap_id in g["capabilities"]:
            if cap_id not in manifest_ids:
                problems.append(f"{role}: capability {cap_id!r} is approved but not in the manifest")
    if problems:
        return problems
    fx = _build(Path("."), data)
    primary, other = fx["primary"], fx["other"]
    if not primary.bound("chat"):
        problems.append("primary: needs a chat capability with at least one bound model")
    if "embeddings" in other.manifest_types():
        problems.append("other: must not ask for embeddings (used to test outside_grant)")
    if not other.bound("chat"):
        problems.append("other: needs a chat capability with at least one bound model")
    elif set(other.capabilities[other.bound("chat")[0]]) & primary.all_models():
        problems.append("other: its chat model must not be bound in primary (used to test outside_grant)")
    for role in ("revoke-self", "revoke-user"):
        if not fx[role].bound("chat"):
            problems.append(f"{role}: needs a chat capability with at least one bound model")
    for role in ("jobs", "jobs-ask", "jobs-idle", "jobs-window", "jobs-battery"):
        if role not in fx.grants:
            continue
        jobs = fx[role]
        renders = [c for c in jobs.manifest["capabilities"] if c["type"] == "long-render" and c["id"] in jobs.capabilities]
        if not any(set(c["constraints"]["for"]) & set(jobs.bound("chat")) for c in renders):
            problems.append(f"{role}: needs an approved long-render whose `for` names a chat capability with a bound model")
    if "jobs-ask" in fx.grants and fx["jobs-ask"].limits["long_jobs_window"] != "ask":
        problems.append("jobs-ask: long_jobs_window must be `ask`")
    if "jobs-idle" in fx.grants and fx["jobs-idle"].limits["long_jobs_window"] != "idle_only":
        problems.append("jobs-idle: long_jobs_window must be `idle_only`")
    if "jobs-window" in fx.grants and not isinstance(fx["jobs-window"].limits["long_jobs_window"], dict):
        problems.append("jobs-window: long_jobs_window must be one daily window")
    for role in ("jobs-idle", "jobs-window"):
        if role in fx.grants and not fx[role].limits["run_on_battery"]:
            problems.append(f"{role}: run_on_battery must be true, so battery power doesn't hold its jobs")
    if "jobs-battery" in fx.grants:
        limits = fx["jobs-battery"].limits
        if limits["run_on_battery"] or limits["long_jobs_window"] != "any_time":
            problems.append("jobs-battery: run_on_battery must be false and long_jobs_window `any_time`")
    for role in ("rate-minute", "rate-concurrent", "manifest-refuse"):
        if role in fx.grants and not fx[role].bound("chat"):
            problems.append(f"{role}: needs a chat capability with at least one bound model")
    if "rate-minute" in fx.grants and not 1 <= fx["rate-minute"].limits["requests_per_minute"] <= 10:
        problems.append("rate-minute: requests_per_minute must be from 1 to 10")
    if "rate-concurrent" in fx.grants and fx["rate-concurrent"].limits["max_concurrent_requests"] != 1:
        problems.append("rate-concurrent: max_concurrent_requests must be 1")
    if "manifest" in fx.grants and len(fx["manifest"].bound("chat")) < 2:
        problems.append("manifest: needs two chat capabilities with a bound model")
    return problems


def _build(path: Path, data: dict[str, Any]) -> Fixture:
    grants = {
        role: GrantFixture(
            role=role,
            app_id=g["app_id"],
            manifest=g["manifest"],
            capabilities={k: list(v) for k, v in g["capabilities"].items()},
            limits=g["limits"],
            expires_at=g.get("expires_at"),
        )
        for role, g in data["grants"].items()
    }
    return Fixture(path=path, grants=grants, no_grant_app_id=data["no_grant_app_id"])


def load(path: str | Path) -> Fixture:
    path = Path(path)
    data = json.loads(path.read_text(encoding="utf-8"))
    problems = fixture_problems(data)
    if problems:
        raise ValueError(f"grants fixture {path} is not usable:\n  " + "\n  ".join(problems))
    return _build(path, data)
