"""Validate the versioned JSON Schemas and representative contract messages."""

import copy
import json
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker, ValidationError


ROOT = Path(__file__).parent / "v1"
SHA = "a" * 40
DIGEST = "registry.example/app@sha256:" + "b" * 64
BASE = {
    "schema_version": 1,
    "tenant_id": "tenant-1",
    "project_id": "project-1",
    "thread_id": "thread-1",
    "brief_id": "brief-1",
    "run_id": "run-1",
}


def validator(name: str) -> Draft202012Validator:
    schema = json.loads((ROOT / f"{name}.schema.json").read_text())
    Draft202012Validator.check_schema(schema)
    return Draft202012Validator(schema, format_checker=FormatChecker())


def accepted(checker: Draft202012Validator, message: dict) -> None:
    checker.validate(message)


def rejected(checker: Draft202012Validator, message: dict) -> None:
    try:
        checker.validate(message)
    except ValidationError:
        return
    raise AssertionError(f"unexpectedly accepted: {message}")


def main() -> None:
    run = {
        **BASE,
        "branch_ref": "refs/heads/horde/run-1",
        "head_commit_sha": SHA,
        "state": "active",
    }
    feedback = {
        **BASE,
        "feedback_id": "feedback-1",
        "target_commit_sha": SHA,
        "author_id": "person-1",
        "body": "Please check the empty state.",
        "created_at": "2026-09-24T19:00:00Z",
        "file_path": "src/main.rs",
        "line": 12,
        "stale": False,
    }
    preview = {
        "schema_version": 1,
        "tenant_id": BASE["tenant_id"],
        "project_id": BASE["project_id"],
        "run_id": BASE["run_id"],
        "branch_ref": run["branch_ref"],
        "commit_sha": SHA,
        "artifact_digest": DIGEST,
        "url": "https://run-1.example.com",
        "state": "ready",
        "updated_at": "2026-09-24T19:01:00Z",
    }
    event = {
        **BASE,
        "schema_version": 1,
        "event_id": "event-1",
        "event_type": "run.checkpoint_verified",
        "occurred_at": "2026-09-24T19:00:00Z",
        "idempotency_key": "checkpoint-1",
        "payload": {"commit_sha": SHA},
    }
    examples = {"run": run, "feedback": feedback, "preview": preview, "event": event}
    for name, message in examples.items():
        checker = validator(name)
        accepted(checker, message)
        wrong_version = copy.deepcopy(message)
        wrong_version["schema_version"] = 2
        rejected(checker, wrong_version)
        missing_scope = copy.deepcopy(message)
        del missing_scope["tenant_id"]
        rejected(checker, missing_scope)
    bad_feedback = copy.deepcopy(feedback)
    del bad_feedback["file_path"]
    rejected(validator("feedback"), bad_feedback)
    bad_preview = copy.deepcopy(preview)
    bad_preview["artifact_digest"] = "registry.example/app:latest"
    rejected(validator("preview"), bad_preview)
    bad_run = copy.deepcopy(run)
    bad_run["branch_ref"] = "refs/heads/horde/evil\nname"
    rejected(validator("run"), bad_run)
    print("4 schemas and representative messages validated")


if __name__ == "__main__":
    main()
