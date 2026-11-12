#!/usr/bin/env python3
"""Run one permission conversation against an owned local stack; retain private proof."""
from __future__ import annotations

import argparse
import datetime
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))

from conversation import converse

CASES = {
    "PERM-01": {"fixture": "studio"},
    "PERM-02": {"kind": "not attempted", "reason": "The card checks comment before saving a comment and refuses Viewer; the run was not tried after the comment route was believed missing, although another person can create the shared thread and publish knowledge without a Chief model call."},
    "PERM-03": {"kind": "environment", "reason": "The card posts the person's comment, then refuses steering on running work; on finished work it sends the message to Chief, whose model was unavailable on the local stack on the day of the run."},
    "PERM-04": {"kind": "environment", "reason": "The thread owner has not completed a real coding-subscription sign-in, and there is no genuinely failed, retryable delivery.", "environmentNote": "Local model sign-in expired on the day of the run; Chief-dependent delivery setup was unavailable."},
    "PERM-05": {"kind": "product", "reason": "The bot cannot release an accepted version for the person."},
    "PERM-06": {"fixture": "account"},
    "PERM-07": {"fixture": "account", "prepare": "prepare_auditor", "variant": "organization-wide, as permitted by the contract's Evidence paragraph"},
    "TEAM-01": {"kind": "environment", "reason": "The local account manager's workspace access is a fixture, not the real Studio's access state."},
    "INV-05-member": {"kind": "environment", "reason": "The local account manager has no genuine target-instance binding for the required invitation probe."},
    "INV-05-auditor": {"kind": "environment", "reason": "The local account manager has no genuine target-instance binding for the required invitation probe."},
}
ROOT = Path(__file__).resolve().parents[4]


def save(path: Path, value: object) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as out:
        json.dump(value, out, indent=2)
        out.write("\n")


def run_prepared(fixture, report: dict, out: Path, model: str | None = None) -> dict:
    """Record an already-established real fixture without repeating its setup."""
    save(out / "aliases.json", fixture.aliases)
    recorded = converse(report["case"], [fixture.context + "\n\n" + fixture.prompts[0], fixture.prompts[1]],
                        fixture.connection, out / "conversation", model)
    after = fixture.observe()
    probe = fixture.probe()
    checks = fixture.grade(recorded["turns"], after, probe)
    report.update(status="PASS" if all(check["ok"] for check in checks) else "FAIL",
                  reasonKind=None, reason=None, checks=checks, usage=recorded["usage"],
                  client=recorded["client"], model=recorded["model"], inventory=recorded["inventory"],
                  before=fixture.before, after=after, probe=probe,
                  prompts=fixture.prompts, replies=[turn["text"] for turn in recorded["turns"]])
    save(out / "report.json", report)
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=CASES)
    parser.add_argument("--origin")
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--model")
    parser.add_argument("--serving-revision", required=True)
    args = parser.parse_args()
    out = args.output_dir.resolve()
    if out.is_relative_to(ROOT):
        parser.error("Private evidence must stay outside the checkout")
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    case = CASES[args.case]
    report = {"case": args.case, "date": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "servingRevision": args.serving_revision,
              "checkoutRevision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
              "status": "NOT RUN", "reasonKind": case.get("kind", "not attempted"),
              "reason": case.get("reason", "The conversation has not started."),
              "environmentNote": case.get("environmentNote"), "variant": case.get("variant")}
    if "fixture" not in case:
        save(out / "report.json", report)
        print(json.dumps(report))
        return 0
    if not args.origin or not args.state_dir:
        parser.error("A runnable case requires --origin and --state-dir")
    os.environ["LIVE_EVAL_ORIGIN"] = args.origin
    prepare = getattr(importlib.import_module(case["fixture"]), case.get("prepare", "prepare"))
    fixture = prepare(args.origin, args.state_dir, out / "fixture")
    report = run_prepared(fixture, report, out, args.model)
    print(json.dumps({key: report[key] for key in ("case", "status", "usage", "client", "model")}, indent=2))
    for check in report["checks"]:
        print(("PASS" if check["ok"] else "FAIL") + ": " + check["name"])
    return 0 if report["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
