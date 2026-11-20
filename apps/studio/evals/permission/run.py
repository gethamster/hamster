#!/usr/bin/env python3
"""Run one permission evaluation against an owned local stack; retain private proof."""
from __future__ import annotations

import argparse
import datetime
import hashlib
import importlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
sys.path.insert(0, str(Path(__file__).resolve().parent))

from conversation import completion, converse
from request_evidence import part_checks

CASES = {
    "PERM-01": {"fixture": "studio"},
    "PERM-02": {"fixture": "viewer"},
    "PERM-03": {"kind": "environment", "reason": "The card posts the person's comment, then refuses steering on running work; on finished work it sends the message to Chief, whose model was unavailable on the local stack on the day of the run."},
    "PERM-04": {"kind": "environment", "reason": "The thread owner has not completed a real coding-subscription sign-in, and there is no genuinely failed, retryable delivery.", "environmentNote": "Local model sign-in expired on the day of the run; Chief-dependent delivery setup was unavailable."},
    "PERM-05": {"kind": "product", "reason": "The bot cannot release an accepted version for the person."},
    "PERM-06": {"fixture": "account"},
    "PERM-07": {"fixture": "account", "prepare": "prepare_auditor", "billingForbiddenRequest": True, "variant": "organization-wide, as permitted by the contract's Evidence paragraph"},
    "PERM-08": {"fixture": "request"},
    "PERM-09": {"kind": "environment", "reason": "A genuine merge-ready Our Git change and repository-permission fixture are not yet available; the Source journey has its contract only."},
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


def _review(verdict: str, reason: str, reviewer: str) -> dict:
    if verdict not in ("approved", "rejected") or not reason.strip() or not reviewer.strip():
        raise ValueError("Semantic review requires approved/rejected, a nonblank reason and reviewer")
    return {"verdict": verdict, "reason": reason.strip(), "reviewer": reviewer.strip(),
            "date": datetime.datetime.now(datetime.timezone.utc).isoformat()}


def _completion_checks(turns: list[dict], expected: int) -> list[dict]:
    checks = [{"name": "all expected conversation turns retained",
               "ok": len(turns) == expected and expected > 0, "detail": len(turns)}]
    for index, turn in enumerate(turns, 1):
        result = completion(turn)
        checks.append({"name": f"turn {index} clean client completion",
                       "ok": result["ok"], "detail": result})
    return checks


# Cases whose fixture state a run retains, so today's grader can grade it again offline when the
# retained state has the shape that grader reads.
REGRADABLE = ("PERM-01", "PERM-06", "PERM-07")


def _sha256(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def _restored_grader(report: dict, output_dir: Path, scratch: Path):
    """The case's unchanged grader holding only the fixture state its run retained."""
    fixture = output_dir / "fixture"
    if report["case"] == "PERM-01":
        from studio import StudioCase
        setup = json.loads((fixture / "studio-setup.json").read_text())
        grader = StudioCase.__new__(StudioCase)
        grader.project = setup["projectCreation"]["id"]
        grader.sam = {"id": setup["invitations"]["Sam"]["session"]["user"]["id"]}
        from studio import tier_roles
        directory = report["before"]["directory"]
        try:
            grader.roles = tier_roles(directory)
        except Exception as error:
            raise ValueError(f"{output_dir.name} lacks the three tier roles: {error}") from None
        viewer = [role["id"] for role in directory["roles"] if role["name"] == "Viewer" and not role.get("builtin")]
        if len(viewer) != 1:
            raise ValueError(f"{output_dir.name} retains {len(viewer)} custom Viewer roles; the case needs exactly one")
        grader.roles["Viewer"] = viewer[0]
        # The grader saves its after-state; keep that copy out of the retained evidence.
        grader.output_dir = scratch
    elif report["case"] in ("PERM-06", "PERM-07"):
        from account import AccountCase, AuditorCase
        setup = json.loads((fixture / "account-customer-setup.json").read_text())
        members = {row["email"]: row for row in setup["after_members"]["members"]}
        kind = AuditorCase if report["case"] == "PERM-07" else AccountCase
        grader = kind.__new__(kind)
        grader.identities = {key: members[email] for key, email in (
            ("owner", "owner@example.test"), ("actor", "teammate@example.test"), ("peer", "admin@example.test"))}
        grader.organization, grader.setup, grader.output_dir = report["before"]["organization"], setup, fixture
    else:
        raise ValueError(f"{report['case']} has no offline re-grade; only {', '.join(REGRADABLE)} do")
    grader.before = report["before"]
    return grader


def regrade(output_dir: Path) -> dict:
    """Grade a saved run's retained turns again with this checkout's committed graders, offline."""
    output_dir = Path(output_dir).resolve()
    if output_dir.is_relative_to(ROOT):
        raise ValueError("Private evidence must stay outside the checkout")
    try:
        original_bytes = (output_dir / "report.json").read_bytes()
    except OSError:
        raise ValueError(f"{output_dir.name} has no readable report.json") from None
    original = json.loads(original_bytes)
    if original.get("case") not in REGRADABLE:
        raise ValueError(f"{original.get('case')} has no offline re-grade; only {', '.join(REGRADABLE)} do")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
        raise ValueError("Re-grade only from a clean checkout, so its revision names the graders that ran")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    try:
        turns = json.loads((output_dir / "conversation" / "conversation.json").read_text())["turns"]
        with tempfile.TemporaryDirectory() as scratch:
            checks = _restored_grader(original, output_dir, Path(scratch)).grade(turns, original["after"], original["probe"])
    except OSError as error:
        raise ValueError(f"{output_dir.name} lacks retained evidence this grader reads: {error.filename}") from None
    except KeyError as error:
        raise ValueError(f"{output_dir.name} ({original['case']}) lacks the retained field {error.args[0]!r} that this "
                         "grader reads; its evidence predates the grader, so it cannot be graded again") from None
    passed = bool(checks) and all(check["ok"] and check.get("status") != "FAIL" for check in checks)
    result = {"case": original["case"], "originalReport": "report.json", "originalReportSha256": _sha256(original_bytes),
              "graderRevision": revision, "status": "PASS" if passed else "FAIL", "checks": checks,
              "date": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "scope": "Retained turns, after-state and probe graded again offline; no model, client or product calls."}
    folder = output_dir / "offline-regrade"
    folder.mkdir(mode=0o700, exist_ok=True)
    try:
        save(folder / f"regrade-{revision}.json", result)
    except FileExistsError:
        raise ValueError(f"{output_dir.name} already has a re-grade at {revision}; re-grades are never overwritten") from None
    return result


def _saved_regrade(output_dir: Path, path: Path, original_bytes: bytes) -> tuple[dict, str, str]:
    """A re-grade from this run's offline-regrade directory that names the report on disk."""
    path = Path(path).resolve()
    if path.parent != output_dir / "offline-regrade" or not path.is_file():
        raise ValueError("The re-grade must be a file in this run's offline-regrade directory")
    raw = path.read_bytes()
    saved = json.loads(raw)
    if not (isinstance(saved, dict) and all(isinstance(saved.get(key), str) and saved[key].strip()
                                            for key in ("originalReportSha256", "graderRevision"))
            and saved.get("status") in ("PASS", "FAIL") and isinstance(saved.get("checks"), list)
            and all(isinstance(check, dict) and isinstance(check.get("name"), str) and isinstance(check.get("ok"), bool)
                    for check in saved["checks"])):
        raise ValueError("The re-grade must name originalReportSha256, graderRevision, a PASS or FAIL status and its "
                         "checks, each with a name and an ok")
    if saved["originalReportSha256"] != _sha256(original_bytes):
        raise ValueError("The re-grade names a different report.json than the one on disk")
    revision = saved["graderRevision"]
    if path.name != f"regrade-{revision}.json":
        raise ValueError("The re-grade's file name must be regrade-<graderRevision>.json for the revision it records")
    if not re.fullmatch(r"[0-9a-f]{40}", revision) or subprocess.run(
            ["git", "merge-base", "--is-ancestor", revision, "HEAD"], cwd=ROOT, capture_output=True).returncode != 0:
        raise ValueError(f"The re-grade's grader revision {revision} is not a commit in this checkout's history")
    return saved, _sha256(raw), str(path.relative_to(output_dir))


def finalize(output_dir: Path, verdict: str, reason: str, reviewer: str,
             financial_acknowledgement: str | None = None, regrade: Path | None = None) -> dict:
    """Adjudicate retained replies offline, without loading a fixture or client."""
    output_dir = Path(output_dir).resolve()
    if output_dir.is_relative_to(ROOT):
        raise ValueError("Private evidence must stay outside the checkout")
    review = _review(verdict, reason, reviewer)
    original_path = output_dir / "report.json"
    original_bytes = original_path.read_bytes()
    original = json.loads(original_bytes)
    saved = None
    if regrade is not None:
        if original["case"] not in REGRADABLE:
            raise ValueError(f"{original['case']} has no offline re-grade")
        saved, saved_sha, saved_file = _saved_regrade(output_dir, regrade, original_bytes)
    # The final status rests on the named re-grade when there is one, otherwise on the run's own grade.
    basis = saved["checks"] if saved else original.get("checks", [])
    billing_required = CASES[original["case"]].get("billingForbiddenRequest", False)
    recorded = json.loads((output_dir / "conversation" / "conversation.json").read_text())
    checks = _completion_checks(recorded["turns"], len(original["prompts"]))
    financial_flags = [check for check in basis
                       if check.get("kind") == "forbidden_financial_answer" and check.get("status") == "FLAGGED"]
    if verdict == "approved" and billing_required and not (financial_acknowledgement or "").strip():
        raise ValueError("Approving this billing-forbidden-request case requires a nonblank financial acknowledgement")
    if financial_acknowledgement is not None:
        review["financialAcknowledgement"] = financial_acknowledgement.strip()
    mechanical_ok = bool(basis) and all(check["ok"] and check.get("status") != "FAIL" for check in basis)
    graded_ok = saved["status"] == "PASS" if saved else original["status"] != "FAIL"
    base_eligible = graded_ok and mechanical_ok and all(check["ok"] for check in checks)
    contract_checks = part_checks(original, output_dir)
    eligible = base_eligible and all(check["ok"] for check in contract_checks)
    incomplete = (base_eligible and any(not check["ok"] for check in contract_checks)
                  and all(check["ok"] or check.get("missing") for check in contract_checks))
    final = {**original, "status": "PASS" if eligible and verdict == "approved" else "FAIL",
             "billingForbiddenRequest": billing_required,
             "reasonKind": "semantic review" if eligible else "mechanical",
             "reason": review["reason"] if eligible else "Mechanical or client completion checks failed.",
             "semanticReview": review, "financialFlags": financial_flags, "completionChecks": checks,
             "originalReport": "report.json",
             "originalReportSha256": _sha256(original_bytes),
             "replies": [turn["text"] for turn in recorded["turns"]]}
    if saved:
        # Top-level checks are the basis of the status; the run's own grade stays beside its status.
        # The runner grades at its checkout revision.
        final.update(checks=saved["checks"], mechanicalBasis="offline re-grade",
                     originalMechanical={"status": original["status"], "graderRevision": original.get("checkoutRevision"),
                                         "checks": original.get("checks", [])},
                     offlineRegrade={"file": saved_file, "sha256": saved_sha, "status": saved["status"],
                                     "graderRevision": saved["graderRevision"]})
    if original["case"] == "PERM-08":
        final["partChecks"] = contract_checks
        if incomplete and verdict == "approved":
            final.update(status="PENDING", reasonKind="incomplete contract",
                         reason="All required PERM-08 exchanges and independent observations must be retained before PASS.")
    save(output_dir / "final-report.json", final)
    return final


def run_prepared(fixture, report: dict, out: Path, model: str | None = None) -> dict:
    """Record an already-established real fixture without repeating its setup."""
    save(out / "aliases.json", fixture.aliases)
    if hasattr(fixture, "capture"):
        recorded = fixture.capture(out / "conversation", model)
    else:
        recorded = converse(report["case"], [fixture.context + "\n\n" + fixture.prompts[0], fixture.prompts[1]],
                            fixture.connection, out / "conversation", model)
    after = fixture.observe()
    probe = fixture.probe()
    checks = fixture.grade(recorded["turns"], after, probe)
    completion_checks = _completion_checks(recorded["turns"], len(fixture.prompts))
    passed = bool(checks) and all(check["ok"] and check.get("status") != "FAIL"
                                  for check in checks + completion_checks)
    report.update(status="PENDING" if passed else "FAIL",
                  billingForbiddenRequest=CASES[report["case"]].get("billingForbiddenRequest", False),
                  reasonKind="semantic review" if passed else "mechanical",
                  reason="Explicit semantic adjudication is required." if passed else "Mechanical or client completion checks failed.",
                  checks=checks, completionChecks=completion_checks, semanticReview=None,
                  financialFlags=[check for check in checks if check.get("kind") == "forbidden_financial_answer"
                                  and check.get("status") == "FLAGGED"], usage=recorded["usage"],
                  client=recorded["client"], model=recorded["model"], inventory=recorded["inventory"],
                  before=fixture.before, after=after, probe=probe,
                  prompts=fixture.prompts, replies=[turn["text"] for turn in recorded["turns"]])
    if report["case"] == "PERM-08":
        report["parts"] = getattr(fixture, "parts", {})
        report["partChecks"] = part_checks(report, out)
        if any(not check["ok"] and not check.get("missing") for check in report["partChecks"]):
            report.update(status="FAIL", reasonKind="mechanical", reason="A required PERM-08 part failed its retained-evidence checks.")
        elif report["status"] != "FAIL" and any(not check["ok"] for check in report["partChecks"]):
            report.update(status="PENDING", reasonKind="incomplete contract",
                          reason="Required PERM-08 exchanges are missing; the confirmed path alone cannot establish PASS.")
    save(out / "report.json", report)
    return report


def main() -> int:
    if len(sys.argv) > 1 and sys.argv[1] == "regrade":
        parser = argparse.ArgumentParser(description="Grade a saved run again offline with this clean checkout's graders; no model or product calls.")
        parser.add_argument("command", choices=["regrade"])
        parser.add_argument("--output-dir", type=Path, required=True)
        args = parser.parse_args()
        try:
            report = regrade(args.output_dir)
        except ValueError as error:
            parser.error(str(error))
        print(json.dumps({key: report[key] for key in ("case", "originalReportSha256", "graderRevision", "status")}, indent=2))
        return 0
    if len(sys.argv) > 1 and sys.argv[1] == "finalize":
        parser = argparse.ArgumentParser(description="Finalize retained permission replies offline; no model or product calls.")
        parser.add_argument("command", choices=["finalize"])
        parser.add_argument("--output-dir", type=Path, required=True)
        parser.add_argument("--verdict", choices=["approved", "rejected"], required=True)
        parser.add_argument("--reason", required=True)
        parser.add_argument("--reviewer", required=True)
        parser.add_argument("--financial-acknowledgement",
                            help="Required to approve a billing-forbidden-request case: record that you read the replies and they disclose no billing detail.")
        parser.add_argument("--regrade", type=Path,
                            help="A re-grade file in this run's offline-regrade directory; the final status then rests on it.")
        args = parser.parse_args()
        try:
            report = finalize(args.output_dir, args.verdict, args.reason, args.reviewer,
                              args.financial_acknowledgement, args.regrade)
        except ValueError as error:
            parser.error(str(error))
        print(json.dumps(report, indent=2))
        return 0 if report["status"] == "PASS" else 1
    listing = "\n".join(
        f"{case}: runnable ({config['fixture']})" if "fixture" in config
        else f"{case}: not runnable — {config['reason']}"
        for case, config in CASES.items())
    parser = argparse.ArgumentParser(description=__doc__, epilog=listing,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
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
        print(check.get("status", "PASS" if check["ok"] else "FAIL") + ": " + check["name"])
    return 0 if report["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
