"""Validate the versioned JSON Schemas and representative contract messages."""

import copy
import base64
import hashlib
import hmac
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
        "branch_ref": run["branch_ref"],
        "commit_sha": SHA,
    }
    checkpoint = {
        "tenant_id": BASE["tenant_id"],
        "project_id": BASE["project_id"],
        "thread_id": BASE["thread_id"],
        "brief_id": BASE["brief_id"],
        "run_id": BASE["run_id"],
        "branch_ref": run["branch_ref"],
        "commit_sha": SHA,
        "validation_id": "validation-1",
        "passed_checks": [["cargo", "test", "--locked"]],
    }
    checkpoint_bytes = json.dumps(checkpoint, separators=(",", ":")).encode()
    signature = hmac.new(b"B" * 32, b"horde-run-checkpoint-v1\0" + checkpoint_bytes, hashlib.sha256).hexdigest()
    attestation = {
        "algorithm": "hmac-sha256",
        "payload_b64": base64.b64encode(checkpoint_bytes).decode(),
        "signature_hex": signature,
    }
    preview_request = {
        "checkpoint_payload_b64": attestation["payload_b64"],
        "checkpoint_signature_hex": signature,
    }
    release_request = {
        **preview_request,
        "idempotency_key": "release-1",
        "expected_main_head": "c" * 40,
        "preview_id": "preview-1",
        "artifact_digest": DIGEST,
    }
    acceptance = {
        "tenant_id": BASE["tenant_id"],
        "project_id": BASE["project_id"],
        "thread_id": BASE["thread_id"],
        "brief_id": BASE["brief_id"],
        "run_id": BASE["run_id"],
        "branch_ref": run["branch_ref"],
        "commit_sha": SHA,
        "validation_id": "validation-1",
        "preview_id": "preview-1",
        "artifact_digest": DIGEST,
        "decision": "accept",
        "actor_id": "person-1",
        "accepted_at": "2026-09-24T19:02:00Z",
    }
    acceptance_bytes = json.dumps(acceptance, separators=(",", ":")).encode()
    release_request["acceptance_payload_b64"] = base64.b64encode(acceptance_bytes).decode()
    release_request["acceptance_signature_hex"] = hmac.new(
        b"A" * 32, b"adam-run-acceptance-v1\0" + acceptance_bytes, hashlib.sha256
    ).hexdigest()
    preview_record = {
        "schema_version": 1,
        "preview_id": "preview-1",
        "tenant_id": BASE["tenant_id"],
        "project_id": BASE["project_id"],
        "thread_id": BASE["thread_id"],
        "brief_id": BASE["brief_id"],
        "run_id": BASE["run_id"],
        "branch_ref": run["branch_ref"],
        "commit_sha": SHA,
        "validation_id": "validation-1",
        "artifact_digest": DIGEST,
        "build_id": "build-1",
        "url": "https://run-1.example.com",
        "state": "ready",
        "reason": None,
        "updated_at": "2026-09-24T19:01:00Z",
    }
    release_record = {
        "schema_version": 1,
        "idempotency_key": release_request["idempotency_key"],
        "tenant_id": BASE["tenant_id"],
        "project_id": BASE["project_id"],
        "thread_id": BASE["thread_id"],
        "brief_id": BASE["brief_id"],
        "run_id": BASE["run_id"],
        "branch_ref": run["branch_ref"],
        "validation_id": checkpoint["validation_id"],
        "preview_id": preview_record["preview_id"],
        "actor_id": acceptance["actor_id"],
        "state": "succeeded",
        "commit_sha": SHA,
        "artifact_digest": DIGEST,
        "reason": None,
        "updated_at": "2026-09-24T19:03:00Z",
    }
    http_error = {
        "schema_version": 1,
        "error": {
            "code": "outcome_unknown",
            "message": "Operation outcome is unknown; reconcile its identity.",
            "retryable": False,
        },
    }
    examples = {
        "http-error": http_error,
        "run": run,
        "feedback": feedback,
        "preview": preview,
        "event": event,
        "checkpoint-payload": checkpoint,
        "checkpoint-attestation": attestation,
        "preview-request": preview_request,
        "release-request": release_request,
        "preview-record": preview_record,
        "release-record": release_record,
        "acceptance-payload": acceptance,
        "run-main-head-request": {"task": BASE["run_id"]},
        "run-main-head-response": {
            "run_id": BASE["run_id"],
            "project_id": BASE["project_id"],
            "branch_ref": "refs/heads/main",
            "commit_sha": "c" * 40,
            "expected_main_head": "c" * 40,
        },
        "run-events-request": {"task": BASE["run_id"], "after": 0, "limit": 100},
        "run-events-response": {"events": [event], "next_cursor": 1, "has_more": False},
        "action-intent-request": {
            **{key: BASE[key] for key in ("tenant_id", "project_id", "thread_id", "brief_id")},
            "kind": "run",
            "source_finding_id": "finding-1",
            "policy_id": "routine-repair",
            "objective": "Repair the failing service test.",
            "repo": "/registered/repo",
        },
        "action-intent-response": {
            "intent_id": "intent-1",
            "run_id": BASE["run_id"],
            "thread_id": BASE["thread_id"],
            "brief_id": BASE["brief_id"],
            "branch_ref": run["branch_ref"],
            "state": "submitted",
        },
    }
    for name, message in examples.items():
        checker = validator(name)
        accepted(checker, message)
        missing_field = copy.deepcopy(message)
        del missing_field[next(iter(checker.schema["required"]))]
        rejected(checker, missing_field)
        if "schema_version" in message:
            wrong_version = copy.deepcopy(message)
            wrong_version["schema_version"] = 2
            rejected(checker, wrong_version)
    branch_checkpoint = {**checkpoint, "tree_sha": "d" * 40,
                         "expected_main_head": "c" * 40,
                         "artifact_digest": DIGEST, "build_id": "build-1"}
    accepted(validator("checkpoint-payload"), branch_checkpoint)
    for field in ("tree_sha", "expected_main_head", "artifact_digest"):
        invalid = {**branch_checkpoint, field: "mutable-or-invalid"}
        rejected(validator("checkpoint-payload"), invalid)
    promoted = {**release_record, "validated_tree_sha": "d" * 40,
                "expected_main_head": "c" * 40, "merge_commit_sha": "e" * 40}
    accepted(validator("release-record"), promoted)
    for name, message in (("preview", preview), ("preview-record", preview_record)):
        for origin in ("http://127.0.0.1:17430", "http://127.0.0.1:17430/", "http://localhost:17430/", "http://[::1]:17430/"):
            accepted(validator(name), {**message, "url": origin})
        for origin in ("http://public.example/", "http://localhost.attacker.example/", "http://127.0.0.1.attacker.example/"):
            rejected(validator(name), {**message, "url": origin})
    error_checker = validator("http-error")
    for change in (
        {"retryable": "false"},
        {"retryable": True},
        {"code": ""},
        {"code": "internal error"},
        {"message": ""},
        {"details": "untrusted upstream diagnostics"},
    ):
        invalid_error = copy.deepcopy(http_error)
        invalid_error["error"].update(change)
        rejected(error_checker, invalid_error)
    transient_error = copy.deepcopy(http_error)
    transient_error["error"].update(code="unavailable", retryable=True)
    accepted(error_checker, transient_error)
    bad_feedback = copy.deepcopy(feedback)
    del bad_feedback["file_path"]
    rejected(validator("feedback"), bad_feedback)
    bad_preview = copy.deepcopy(preview)
    bad_preview["artifact_digest"] = "registry.example/app:latest"
    rejected(validator("preview"), bad_preview)
    bad_record = copy.deepcopy(preview_record)
    bad_record["artifact_digest"] = None
    rejected(validator("preview-record"), bad_record)
    bad_acceptance = copy.deepcopy(acceptance)
    bad_acceptance["decision"] = "reject"
    rejected(validator("acceptance-payload"), bad_acceptance)
    bad_run = copy.deepcopy(run)
    bad_run["branch_ref"] = "refs/heads/horde/evil\nname"
    rejected(validator("run"), bad_run)
    for system_event in examples["run-events-response"]["events"]:
        accepted(validator("event"), system_event)
    vector = hmac.new(b"B" * 32, b'horde-run-checkpoint-v1\0{"run_id":"run-1"}', hashlib.sha256).hexdigest()
    assert vector == "e15cecc20555668b8f23e261159e379e8a9c34b144e425826e528a1a77eda5c5"
    print(f"{len(examples)} schemas, representative messages, and checkpoint signature vector validated")


if __name__ == "__main__":
    main()
