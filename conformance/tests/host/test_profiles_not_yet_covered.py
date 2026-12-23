"""Audio, Jobs and Media profiles (spec/07-conformance.md §7.1).

Jobs checks are in test_jobs.py (step 1 of conformance/plans/jobs.md). What
the later steps add, and the Audio and Media profiles, are skeletons here,
skipped with "not yet covered", so that the gaps show in every run.
"""

from __future__ import annotations

import pytest

from oml_conformance.client import assert_error
from oml_conformance.schemas import assert_valid_response

NOT_YET = "not yet covered by this version of the suite"


@pytest.mark.profile("jobs")
def test_list_jobs(primary):
    """spec/05-jobs-and-queue.md §5.2.3: GET /oml/v0/jobs lists this grant's jobs."""
    data = primary.get_ok("/oml/v0/jobs")
    assert_valid_response("/oml/v0/jobs", "get", "200", data)


@pytest.mark.profile("jobs")
def test_unknown_job_is_job_not_found(primary):
    """spec/04-api.md §4.9: job_not_found for no such job for this grant."""
    assert_error(primary.get("/oml/v0/jobs/oml-conformance-no-such-job"), "job_not_found")


@pytest.mark.profile("jobs")
@pytest.mark.parametrize(
    "what",
    [
        "user pause, resume and cancel on the host (§5.2.3); plan step 2",
        "asking for each job: awaiting_approval, now, later, refuse (§5.4); plan step 2",
        "segments saved before done; no re-render after restart (§5.2.2); plan step 3",
        "per-app limit max_job_hours (§5.4)",
    ],
)
def test_jobs_skeleton(what):
    pytest.skip(f"{NOT_YET}: {what}")


@pytest.mark.profile("audio")
@pytest.mark.parametrize(
    "what",
    [
        "transcription, audio/wav accepted (§4.7)",
        "speech, wav by default, streamed audio (§4.7)",
        "payload_too_large for long speech text (§4.7)",
        "voices scoped to the grant and deleted with it (§4.7, §7.2.7)",
        "consent_required for a voice (§4.7)",
    ],
)
def test_audio_skeleton(what):
    pytest.skip(f"{NOT_YET}: {what}")


@pytest.mark.profile("media")
@pytest.mark.parametrize(
    "what",
    [
        "image generation, b64_json only; url is unsupported_parameter (§4.8)",
        "image size within max_width and max_height (§4.8)",
        "image edits only with the edit operation (§4.8)",
        "music as jobs (§3.2)",
    ],
)
def test_media_skeleton(what):
    pytest.skip(f"{NOT_YET}: {what}")
