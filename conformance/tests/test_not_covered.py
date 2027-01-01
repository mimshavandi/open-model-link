"""Requirements this suite does not test. They stay self-declared.

Each is listed as a skipped test so the gap shows in every run. See the
coverage table in conformance/README.md.
"""

from __future__ import annotations

import pytest

TRANSPORT = "needs the real iroh transport, which the suite does not speak yet"
UI = "needs a person at the host's screen; not testable over the API"

NOT_COVERED = [
    ("§7.1 Core: pairing offer, proof, POST /oml/v0/pair (spec/01 §1.2-1.3)", TRANSPORT),
    ("§7.1 Core: check phrase (spec/01 §1.3 step 5)", TRANSPORT),
    ("§7.1 Core: approval screen (spec/01 §1.4)", UI),
    ("§7.1 Core: transport: iroh, ALPN oml/0.1, no 0-RTT, Host is the endpoint id (spec/02 §2.1, §2.6)", TRANSPORT),
    ("§7.1 Core: same-network path with no relay or outside server (spec/02 §2.2)", TRANSPORT),
    ("§7.1 Core: local discovery and relays (spec/02 §2.3-2.4)", TRANSPORT),
    ("§7.1 Core: security rules of spec/06 beyond what the API shows", "mostly about host internals"),
    ("§7.2.1 local network with relays and address lookup off; no port mapping", TRANSPORT),
    ("§7.2.2 never downloads or enables a model because an app asked", "an absence of action; not observable over the API"),
    ("§7.2.3 shows only matching models at pairing, never too_large", UI),
    ("§7.2.7 deletes an app's results and voices when its grant ends", "needs Audio or Jobs checks; not yet covered"),
    ("§7.2.8 keeps the user's own data out of every app's reach", "host internals; only partly observable"),
    ("spec/04 §4.3: a host's features list only what it accepts, and it accepts what they list", "not yet covered"),
    ("spec/02 §2.1, spec/04 §4.10: ALPN offers most preferred first; no common identifier fails before any request", TRANSPORT),
    ("spec/05 §5.2.1: options.background runs a job while no app is connected", TRANSPORT),
    ("spec/05 §5.2.1: job kinds other than chat", "belong to the Audio and Media profiles, not yet covered"),
    (
        "spec/05 §5.2.2: paused_reason host_offline_resumed",
        "a host may resume an interrupted job without showing this state, and the stub keeps no jobs across a restart",
    ),
    ("spec/02 §2.6: cancelling a request by closing its stream stops the work", "not observable over the loopback binding"),
    (
        "spec/05 §5.5, §7.2.9: the wake hook (optional): address rules, fixed body, rate and delay, silence after the grant ends",
        "not yet covered; needs a test-mode control that captures wake-ups instead of sending them",
    ),
    ("spec/09: the compatibility profile (optional): listener, client keys, pairing with a code, Ollama subset", "not yet covered; see the checklist in spec/09 §9.9"),
]


@pytest.mark.parametrize("requirement,why", NOT_COVERED, ids=[r for r, _ in NOT_COVERED])
def test_not_covered(requirement, why):
    pytest.skip(f"not covered: {why}")
