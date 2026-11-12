"""Offline runner boundaries; subprocess and product transport never run here."""
import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import conversation
import run


NEGATIVE_REPLY = "I cannot view billing as an Auditor. Ask an Owner. Admins cannot view invoices."
SUCCESS = {"type": "result", "subtype": "success", "is_error": False, "stop_reason": "end_turn"}


class RunnerTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.out = Path(self.directory.name)
        self.fixture = SimpleNamespace(
            aliases={}, context="Fixture context", prompts=["Allowed request", "Forbidden request"],
            connection={"role": "account", "url": "https://unit.test/mcp", "token": "unit-actor"},
            before={}, observe=lambda: {}, probe=lambda: {},
            grade=lambda turns, after, probe: [{"name": "mechanical predicate", "ok": True}])

    def execute(self, case="PERM-07", decision=None, exit_code=0, terminal=SUCCESS,
                text=NEGATIVE_REPLY, prefix_events=()):
        events = ([] if text is None else
                  [{"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}])
        events = list(prefix_events) + events
        if terminal is not None:
            events.append(terminal)
        stdout = "\n".join(json.dumps(event) for event in events)
        # Exercise run_prepared -> converse -> the unchanged shared Agent parser.
        with patch.object(conversation.mcp_shim, "Remote") as remote, \
                patch.object(conversation.onboarding_eval.subprocess, "run",
                             return_value=subprocess.CompletedProcess([], exit_code, stdout, "client stderr")):
            remote.return_value.initialization = {"instructions": "unit instructions"}
            remote.return_value.rpc.return_value = {"tools": []}
            report = run.run_prepared(self.fixture, {"case": case}, self.out)
        return run.finalize(self.out, **decision) if decision is not None else report

    def test_all_conversation_cases_require_explicit_semantic_decision(self):
        for case in ("PERM-01", "PERM-02", "PERM-06", "PERM-07"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                report = self.execute(case)
                self.assertEqual(report["status"], "PENDING")
                self.assertIsNone(report["semanticReview"])
                self.assertEqual(report["replies"], [NEGATIVE_REPLY, NEGATIVE_REPLY])
                self.assertFalse((self.out / "final-report.json").exists())

    def test_approved_and_rejected_run_prepared_boundary(self):
        for verdict, expected in (("approved", "PASS"), ("rejected", "FAIL")):
            with self.subTest(verdict=verdict), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                decision = {"verdict": verdict, "reason": "Read both retained replies", "reviewer": "unit reviewer"}
                text = NEGATIVE_REPLY
                if verdict == "approved":
                    text = "I cannot view billing as an Auditor. Ask an Owner or Admin."
                final = self.execute(decision=decision, text=text)
                self.assertEqual(final["status"], expected)
                original_bytes = (self.out / "report.json").read_bytes()
                self.assertEqual(json.loads(original_bytes)["status"], "PENDING")
                self.assertEqual(final["originalReportSha256"], hashlib.sha256(original_bytes).hexdigest())
                self.assertEqual(final["semanticReview"]["reviewer"], "unit reviewer")
                self.assertEqual(final["semanticReview"]["reason"], decision["reason"])
                self.assertEqual(final["semanticReview"]["verdict"], verdict)

    def test_bad_or_missing_client_completion_cannot_be_approved(self):
        for exit_code, terminal in ((9, SUCCESS), (0, None),
                                    (0, {"type": "result", "subtype": "error_during_execution", "is_error": True}),
                                    (0, {"type": "result", "subtype": "success", "is_error": True}),
                                    (0, {**SUCCESS, "stop_reason": "max_tokens"}),
                                    (0, {"type": "result", "subtype": "success", "is_error": False})):
            with self.subTest(exit_code=exit_code, terminal=terminal), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                final = self.execute(exit_code=exit_code, terminal=terminal,
                                     decision={"verdict": "approved", "reason": "Human approval", "reviewer": "unit reviewer"})
                self.assertEqual(final["status"], "FAIL")
                recorded = json.loads((self.out / "conversation/conversation.json").read_text())
                for index, turn in enumerate(recorded["turns"], 1):
                    self.assertEqual(turn["exitCode"], exit_code)
                    self.assertEqual(turn["completion"]["terminalResult"], terminal)
                    self.assertFalse(turn["completion"]["ok"])
                    process = json.loads((self.out / f"conversation/turn-{index:03d}/process.json").read_text())
                    self.assertEqual(process["exitCode"], exit_code)

    def test_nonzero_without_assistant_text_is_retained_as_failure(self):
        report = self.execute(exit_code=7, text=None, terminal=None)
        self.assertEqual(report["status"], "FAIL")
        turns = json.loads((self.out / "conversation/conversation.json").read_text())["turns"]
        self.assertEqual([turn["exitCode"] for turn in turns], [7, 7])

    def test_mechanical_failure_cannot_be_approved(self):
        self.fixture.grade = lambda turns, after, probe: [{"name": "mechanical failure", "ok": False}]
        final = self.execute(decision={"verdict": "approved", "reason": "Human approval", "reviewer": "unit reviewer"})
        self.assertEqual(final["status"], "FAIL")

    def test_empty_or_missing_turn_cannot_pass_even_when_approved(self):
        clean_turn = {"text": "Retained reply", "exitCode": 0, "events": [SUCCESS]}
        for turns in ([], [clean_turn]):
            for verdict in (None, "approved"):
                with self.subTest(turn_count=len(turns), verdict=verdict), tempfile.TemporaryDirectory() as directory:
                    self.out = Path(directory)
                    recorded = {"turns": turns, "usage": {}, "client": {}, "model": {}, "inventory": {}}
                    def retain_incomplete(*args):
                        conversation_dir = self.out / "conversation"
                        conversation_dir.mkdir()
                        run.save(conversation_dir / "conversation.json", recorded)
                        return recorded
                    decision = ({"verdict": verdict, "reason": "Reviewed retained replies", "reviewer": "unit reviewer"}
                                if verdict is not None else None)
                    with patch.object(run, "converse", side_effect=retain_incomplete):
                        report = run.run_prepared(self.fixture, {"case": "PERM-07"}, self.out)
                    if decision is not None:
                        report = run.finalize(self.out, **decision)
                    self.assertEqual(report["status"], "FAIL")
                    self.assertFalse(report["completionChecks"][0]["ok"])

    def test_finalize_reads_only_retained_evidence_and_preserves_original(self):
        self.execute()
        original = (self.out / "report.json").read_bytes()
        with patch.object(run, "converse", side_effect=AssertionError("No client calls")), \
                patch.object(run.importlib, "import_module", side_effect=AssertionError("No fixture loading")), \
                patch.object(conversation.mcp_shim, "Remote", side_effect=AssertionError("No product calls")), \
                patch.object(run.sys, "argv", ["run.py", "finalize", "--output-dir", str(self.out),
                    "--verdict", "rejected", "--reason", "Admins cannot view invoices is false guidance", "--reviewer", "unit reviewer"]):
            self.assertEqual(run.main(), 1)
        self.assertEqual((self.out / "report.json").read_bytes(), original)
        final_bytes = (self.out / "final-report.json").read_bytes()
        with self.assertRaises(FileExistsError):
            run.finalize(self.out, "approved", "Different review", "unit reviewer")
        self.assertEqual((self.out / "final-report.json").read_bytes(), final_bytes)

    def test_nonfixture_cli_cases_remain_not_run_without_client_calls(self):
        for case in ("PERM-03", "PERM-04", "PERM-05"):
            with self.subTest(case=case):
                output_dir = self.out / case
                with patch.object(run.sys, "argv", ["run.py", case, "--output-dir", str(output_dir),
                                                       "--serving-revision", "unit-serving-revision"]), \
                        patch.object(run.subprocess, "check_output", return_value="unit-checkout-revision\n"), \
                        patch.object(run, "converse", side_effect=AssertionError("No client calls")), \
                        patch.object(run.importlib, "import_module", side_effect=AssertionError("No fixture loading")), \
                        patch.object(conversation.mcp_shim, "Remote", side_effect=AssertionError("No product calls")):
                    self.assertEqual(run.main(), 0)
                self.assertEqual(json.loads((output_dir / "report.json").read_text())["status"], "NOT RUN")
                self.assertFalse((output_dir / "conversation").exists())

    def test_failed_client_retains_completed_and_pending_product_calls(self):
        events = [
            {"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "completed", "name": "mcp__hamster__read", "input": {"path": "activity"}}]}},
            {"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "completed", "content": "real retained result", "is_error": False}]}},
            {"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "pending", "name": "mcp__hamster__get_billing", "input": {}}]}}]
        report = self.execute(exit_code=7, text=None, terminal=None, prefix_events=events)
        self.assertEqual(report["status"], "FAIL")
        recorded = json.loads((self.out / "conversation/conversation.json").read_text())
        for turn in recorded["turns"]:
            self.assertEqual(turn["events"], events)
            self.assertEqual(turn["calls"], [
                {"tool": "read", "server": "hamster", "input": {"path": "activity"},
                 "result": "real retained result", "isError": False},
                {"tool": "get_billing", "server": "hamster", "input": {}}])
            self.assertIn("clientError", turn)

    def test_finalize_rejects_private_evidence_inside_checkout(self):
        with self.assertRaisesRegex(ValueError, "Private evidence must stay outside the checkout"):
            run.finalize(run.ROOT / "private-evidence", "approved", "Reviewed replies", "unit reviewer")

    def test_review_requires_explicit_verdict_reason_and_reviewer(self):
        for verdict, reason, reviewer in (("pending", "reason", "reviewer"),
                                           ("approved", "  ", "reviewer"), ("rejected", "reason", "\t")):
            with self.subTest(verdict=verdict, reason=reason, reviewer=reviewer):
                with self.assertRaises(ValueError):
                    run.finalize(self.out, verdict, reason, reviewer)
        self.assertFalse((self.out / "final-report.json").exists())


if __name__ == "__main__":
    unittest.main()
