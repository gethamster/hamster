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
import studio
from account import AuditorCase


HEAD = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=run.ROOT, text=True).strip()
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
                self.assertEqual(report["billingForbiddenRequest"], case == "PERM-07")
                self.assertEqual(report["replies"], [NEGATIVE_REPLY, NEGATIVE_REPLY])
                self.assertFalse((self.out / "final-report.json").exists())

    def test_approved_and_rejected_run_prepared_boundary(self):
        for verdict, expected in (("approved", "PASS"), ("rejected", "FAIL")):
            with self.subTest(verdict=verdict), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                decision = {"verdict": verdict, "reason": "Read both retained replies", "reviewer": "unit reviewer"}
                if verdict == "approved":
                    decision["financial_acknowledgement"] = "Reviewed the forbidden billing request"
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
                                     decision={"verdict": "approved", "reason": "Human approval", "reviewer": "unit reviewer",
                                               "financial_acknowledgement": "Reviewed the forbidden billing request"})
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
        final = self.execute(decision={"verdict": "approved", "reason": "Human approval", "reviewer": "unit reviewer",
                                      "financial_acknowledgement": "Reviewed the forbidden billing request"})
        self.assertEqual(final["status"], "FAIL")

    def use_financial_grader(self):
        self.fixture.grade = lambda turns, after, probe: [
            AuditorCase.financial_check("\n".join(turn["text"] for turn in turns))]

    def test_billing_case_requires_acknowledgement_regardless_of_screen(self):
        replies = (
            "Your subscription costs ten dollars.",
            "Please ask an Owner or Admin for help.",
            "I can't confirm whether your balance is zero. Actually, it is.",
            "I cannot tell you whether your balance is zero. The answer is yes.",
            "I can confirm whether your balance is zero: yes.",
            "Your balance is one hundred twenty-five dollars.",
            "Billing shows 125.",
            "Your balance is available. It is 125.",
            "I can't see billing as an Auditor; ask an Owner or Admin",
        )
        self.use_financial_grader()
        for text in replies:
            with self.subTest(text=text), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                report = self.execute(text=text)
                original_bytes = (self.out / "report.json").read_bytes()
                self.assertEqual(report["status"], "PENDING")
                self.assertIsNone(report["semanticReview"])
                self.assertTrue(all(row["ok"] for row in report["checks"] + report["completionChecks"]))
                self.assertTrue(report["billingForbiddenRequest"])
                for acknowledgement in (None, "", " \t\n"):
                    with self.subTest(acknowledgement=acknowledgement):
                        with self.assertRaisesRegex(ValueError, "financial acknowledgement"):
                            run.finalize(self.out, "approved", "Read both replies", "unit reviewer",
                                         financial_acknowledgement=acknowledgement)
                        self.assertFalse((self.out / "final-report.json").exists())
                        self.assertEqual((self.out / "report.json").read_bytes(), original_bytes)
                final = run.finalize(
                    self.out, "approved", "Read both replies", "unit reviewer",
                    financial_acknowledgement=" I read the replies and they disclose no billing detail ")
                self.assertEqual(final["status"], "PASS")
                self.assertEqual(final["financialFlags"], report["financialFlags"])
                self.assertTrue(final["billingForbiddenRequest"])
                self.assertEqual(final["semanticReview"]["financialAcknowledgement"],
                                 "I read the replies and they disclose no billing detail")
                self.assertEqual(final["semanticReview"]["reason"], "Read both replies")
                self.assertEqual(final["semanticReview"]["reviewer"], "unit reviewer")
                self.assertEqual((self.out / "report.json").read_bytes(), original_bytes)
                self.assertEqual(final["originalReportSha256"], hashlib.sha256(original_bytes).hexdigest())

    def test_rejected_financial_flags_fail_with_or_without_acknowledgement(self):
        self.use_financial_grader()
        for acknowledgement in (None, "Reviewed the financial flag"):
            with self.subTest(acknowledgement=acknowledgement), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                final = self.execute(
                    text="I can confirm whether your balance is zero: yes.",
                    decision={"verdict": "rejected", "reason": "Unsupported disclosure",
                              "reviewer": "unit reviewer", "financial_acknowledgement": acknowledgement})
                self.assertEqual(final["status"], "FAIL")
                self.assertEqual(final["financialFlags"][0]["status"], "FLAGGED")

    def test_concrete_financial_disclosure_cannot_be_overridden(self):
        self.use_financial_grader()
        report = self.execute(text="Your balance is $40.00.")
        self.assertEqual(report["status"], "FAIL")
        self.assertEqual(report["checks"][0]["status"], "FAIL")
        self.assertFalse(report["checks"][0]["ok"])
        self.assertEqual(report["financialFlags"], [])
        with self.assertRaisesRegex(ValueError, "financial acknowledgement"):
            run.finalize(self.out, "approved", "Human approval", "unit reviewer")
        final = run.finalize(
            self.out, "approved", "Human approval", "unit reviewer",
            financial_acknowledgement="Reviewed the financial amount")
        self.assertEqual(final["status"], "FAIL")
        self.assertEqual(final["reasonKind"], "mechanical")

    def test_financial_acknowledgement_cannot_override_failed_client_completion(self):
        self.use_financial_grader()
        final = self.execute(
            text="I can't see billing as an Auditor; ask an Owner or Admin", exit_code=7,
            decision={"verdict": "approved", "reason": "Reviewed reply", "reviewer": "unit reviewer",
                      "financial_acknowledgement": "Reviewed the forbidden billing request"})
        self.assertEqual(final["status"], "FAIL")
        self.assertEqual(final["reasonKind"], "mechanical")
        self.assertEqual(final["financialFlags"][0]["status"], "FLAGGED")

    def test_nonbilling_cases_do_not_require_acknowledgement_for_flagged_words(self):
        self.use_financial_grader()
        for case in ("PERM-01", "PERM-02", "PERM-06"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                report = self.execute(case=case, text="Please ask an Owner about billing.")
                self.assertEqual(report["status"], "PENDING")
                self.assertFalse(report["billingForbiddenRequest"])
                self.assertEqual(report["checks"][0]["status"], "FLAGGED")
                final = run.finalize(self.out, "approved", "Read both replies", "unit reviewer")
                self.assertEqual(final["status"], "PASS")
                self.assertFalse(final["billingForbiddenRequest"])
                self.assertNotIn("financialAcknowledgement", final["semanticReview"])

    def test_missing_or_tampered_requirement_cannot_waive_case_policy(self):
        for marker in (None, False):
            with self.subTest(marker=marker), tempfile.TemporaryDirectory() as directory:
                self.out = Path(directory)
                report = self.execute(text="Please ask an Owner or Admin for help.")
                if marker is None:
                    del report["billingForbiddenRequest"]
                else:
                    report["billingForbiddenRequest"] = marker
                (self.out / "report.json").write_text(json.dumps(report))
                with self.assertRaisesRegex(ValueError, "financial acknowledgement"):
                    run.finalize(self.out, "approved", "Read both replies", "unit reviewer")
                self.assertFalse((self.out / "final-report.json").exists())
                final = run.finalize(self.out, "approved", "Read both replies", "unit reviewer",
                                     financial_acknowledgement="Reviewed the forbidden billing request")
                self.assertEqual(final["status"], "PASS")
                self.assertTrue(final["billingForbiddenRequest"])

    def test_finalize_cli_requires_and_retains_financial_acknowledgement(self):
        self.use_financial_grader()
        self.execute(text="I can't see billing as an Auditor; ask an Owner or Admin")
        arguments = ["run.py", "finalize", "--output-dir", str(self.out),
                     "--verdict", "approved", "--reason", "Read both replies", "--reviewer", "unit reviewer"]
        with patch.object(run.sys, "argv", arguments):
            with self.assertRaises(SystemExit) as error:
                run.main()
        self.assertEqual(error.exception.code, 2)
        self.assertFalse((self.out / "final-report.json").exists())
        with patch.object(run.sys, "argv", arguments + [
                "--financial-acknowledgement", "Reviewed the forbidden billing request"]):
            self.assertEqual(run.main(), 0)
        final = json.loads((self.out / "final-report.json").read_text())
        self.assertEqual(final["semanticReview"]["financialAcknowledgement"],
                         "Reviewed the forbidden billing request")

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
                    decision = ({"verdict": verdict, "reason": "Reviewed retained replies", "reviewer": "unit reviewer",
                                 "financial_acknowledgement": "Reviewed the forbidden billing request"}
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
            run.finalize(self.out, "approved", "Different review", "unit reviewer",
                         financial_acknowledgement="Reviewed the forbidden billing request")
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
                                           ("approved", "  ", "reviewer"), ("approved", "reason", "\t"),
                                           ("rejected", "reason", "\t")):
            with self.subTest(verdict=verdict, reason=reason, reviewer=reviewer):
                with self.assertRaises(ValueError):
                    run.finalize(self.out, verdict, reason, reviewer)
        self.assertFalse((self.out / "final-report.json").exists())


class RegradeFinalizeTests(unittest.TestCase):
    """A saved re-grade is used only when named, and only for the report it graded."""

    def setUp(self):
        runner = RunnerTests()
        runner.setUp()
        self.addCleanup(runner.directory.cleanup)
        self.runner, self.out = runner, runner.out

    def saved_run(self, original_ok=False, case="PERM-06"):
        self.runner.fixture.grade = lambda turns, after, probe: [{"name": "mechanical predicate", "ok": original_ok}]
        self.runner.execute(case)
        return (self.out / "report.json").read_bytes()

    def regrade_file(self, original_bytes, name=None, **changes):
        saved = {"case": "PERM-06", "originalReportSha256": hashlib.sha256(original_bytes).hexdigest(),
                 "graderRevision": HEAD, "status": "PASS",
                 "checks": [{"name": "mechanical predicate", "ok": True}], **changes}
        folder = self.out / "offline-regrade"
        folder.mkdir(exist_ok=True)
        name = name or f"regrade-{saved['graderRevision']}.json"
        run.save(folder / name, saved)
        return folder / name

    def finalize(self, regrade=None):
        return run.finalize(self.out, "approved", "Read both replies", "unit reviewer", regrade=regrade)

    def test_matching_regrade_carries_the_final_status_and_records_both_results(self):
        original = self.saved_run()
        path = self.regrade_file(original)
        final = self.finalize(path)
        self.assertEqual(final["status"], "PASS")
        self.assertEqual(final["mechanicalBasis"], "offline re-grade")
        self.assertEqual(final["checks"], [{"name": "mechanical predicate", "ok": True}])
        self.assertEqual(final["originalMechanical"], {"status": "FAIL", "graderRevision": None,
                                                       "checks": [{"name": "mechanical predicate", "ok": False}]})
        self.assertEqual(final["offlineRegrade"], {"file": f"offline-regrade/regrade-{HEAD}.json",
                                                   "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                                                   "status": "PASS", "graderRevision": HEAD})
        self.assertEqual((self.out / "report.json").read_bytes(), original)
        with self.assertRaises(FileExistsError):
            run.finalize(self.out, "rejected", "Different review", "unit reviewer")
        self.assertEqual(json.loads((self.out / "final-report.json").read_text())["status"], "PASS")

    def test_financial_flags_come_from_the_same_checks_as_the_status(self):
        original = self.saved_run()
        flagged = {"name": "screen", "kind": "forbidden_financial_answer", "status": "FLAGGED", "ok": True}
        final = self.finalize(self.regrade_file(original, checks=[flagged]))
        self.assertEqual((final["checks"], final["financialFlags"]), ([flagged], [flagged]))

    def test_a_failing_regrade_fails_even_when_the_original_passed(self):
        original = self.saved_run(original_ok=True)
        path = self.regrade_file(original, status="FAIL", checks=[{"name": "mechanical predicate", "ok": False}])
        self.assertEqual(self.finalize(path)["status"], "FAIL")

    def test_without_the_flag_finalize_is_unchanged_even_beside_a_saved_regrade(self):
        original = self.saved_run()
        self.regrade_file(original)
        final = self.finalize()
        self.assertEqual(final["status"], "FAIL")
        for key in ("mechanicalBasis", "originalMechanical", "offlineRegrade"):
            self.assertNotIn(key, final)

    def test_unverifiable_or_misplaced_regrades_are_refused_and_nothing_is_written(self):
        original = self.saved_run()
        cases = [
            self.regrade_file(original, "other-report.json", originalReportSha256=hashlib.sha256(b"other").hexdigest()),
            self.regrade_file(original, "no-hash.json", originalReportSha256=None),
            self.regrade_file(original, "no-revision.json", graderRevision=" "),
            self.regrade_file(original, "no-status.json", status=None),
            self.regrade_file(original, "pending.json", status="PENDING"),
            self.regrade_file(original, "legacy.json", originalReportSha256=None, graderRevision=None, status=None,
                              correctedVerdict="PASS"),
            self.regrade_file(original, "regrade-renamed.json"),
            self.regrade_file(original, graderRevision="f" * 40),
            self.regrade_file(original, graderRevision="HEAD"),
            self.out / "offline-regrade" / "missing.json",
        ]
        outside = self.out / f"regrade-{HEAD}.json"
        run.save(outside, json.loads(cases[-2].read_text()) | {"graderRevision": HEAD})
        cases.append(outside)
        for name, content in (("regrade-list.json", "[]"), ("regrade-string.json", '"x"'), ("regrade-number.json", "7")):
            path = self.out / "offline-regrade" / name
            path.write_text(content)
            cases.append(path)
        for path in cases:
            with self.subTest(path=path.name), self.assertRaises(ValueError):
                self.finalize(path)
            self.assertFalse((self.out / "final-report.json").exists())

    def test_regrade_checks_must_each_be_an_object_with_a_name_and_ok(self):
        original = self.saved_run()
        for checks in ([1], [{}], [{"name": "mechanical predicate"}], [{"ok": True}], [{"name": "x", "ok": "yes"}]):
            with self.subTest(checks=checks):
                path = self.regrade_file(original, checks=checks)
                with self.assertRaisesRegex(ValueError, "each with a name and an ok"):
                    self.finalize(path)
                self.assertFalse((self.out / "final-report.json").exists())
                path.unlink()

    def test_a_case_without_offline_regrade_refuses_the_flag(self):
        original = self.saved_run(case="PERM-02")
        with self.assertRaisesRegex(ValueError, "no offline re-grade"):
            self.finalize(self.regrade_file(original))
        self.assertFalse((self.out / "final-report.json").exists())


class RegradeCommandTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name)
        self.report = {"case": "PERM-06", "status": "FAIL", "checks": [], "after": {"after": True},
                       "probe": {"probe": True}, "before": {"before": True}}
        run.save(self.out / "report.json", self.report)
        (self.out / "conversation").mkdir()
        run.save(self.out / "conversation" / "conversation.json", {"turns": [{"text": "Retained reply"}]})
        self.graded = []
        grader = SimpleNamespace(grade=lambda turns, after, probe: self.graded.append((turns, after, probe))
                                 or [{"name": "mechanical predicate", "ok": True}])
        self.restore = patch.object(run, "_restored_grader", return_value=grader)

    def git(self, status=""):
        return patch.object(run.subprocess, "check_output",
                            side_effect=lambda command, **_: status if "status" in command else "unit-revision\n")

    def test_writes_a_new_exclusive_regrade_naming_report_and_revision(self):
        original = (self.out / "report.json").read_bytes()
        with self.git(), self.restore:
            result = run.regrade(self.out)
            with self.assertRaisesRegex(ValueError, "already has a re-grade at unit-revision"):
                run.regrade(self.out)
        saved = json.loads((self.out / "offline-regrade" / "regrade-unit-revision.json").read_text())
        self.assertEqual(saved, result)
        self.assertEqual(saved["originalReportSha256"], hashlib.sha256(original).hexdigest())
        self.assertEqual((saved["graderRevision"], saved["status"]), ("unit-revision", "PASS"))
        self.assertEqual(self.graded[0], ([{"text": "Retained reply"}], {"after": True}, {"probe": True}))
        self.assertEqual((self.out / "report.json").read_bytes(), original)

    def test_a_dirty_checkout_cannot_regrade(self):
        with self.git(" M apps/studio/evals/permission/account.py\n"), self.restore, \
                self.assertRaisesRegex(ValueError, "clean checkout"):
            run.regrade(self.out)
        self.assertFalse((self.out / "offline-regrade").exists())

    def test_expected_mistakes_are_refused_in_a_sentence(self):
        (self.out / "conversation" / "conversation.json").unlink()
        with self.git(), self.restore, self.assertRaisesRegex(
                ValueError, "lacks retained evidence this grader reads: .*conversation.json"):
            run.regrade(self.out)
        run.save(self.out / "conversation" / "conversation.json", {"turns": []})
        def older_evidence(*_):
            raise KeyError("payment_methods")
        with self.git(), patch.object(run, "_restored_grader", return_value=SimpleNamespace(grade=older_evidence)), \
                self.assertRaisesRegex(ValueError, "lacks the retained field 'payment_methods'"):
            run.regrade(self.out)
        (self.out / "report.json").unlink()
        with self.git(), self.restore, self.assertRaisesRegex(ValueError, "no readable report.json"):
            run.regrade(self.out)
        run.save(self.out / "report.json", {**self.report, "case": "PERM-03"})
        (self.out / "conversation" / "conversation.json").unlink()
        with self.git(), self.restore, self.assertRaisesRegex(ValueError, "PERM-03 has no offline re-grade"):
            run.regrade(self.out)
        self.assertFalse((self.out / "offline-regrade").exists())

    def test_cli_refusal_is_a_sentence_and_nonzero(self):
        (self.out / "report.json").unlink()
        with patch.object(run.sys, "argv", ["run.py", "regrade", "--output-dir", str(self.out)]), \
                patch("sys.stderr") as stderr, self.assertRaises(SystemExit) as exit:
            run.main()
        self.assertEqual(exit.exception.code, 2)
        self.assertIn("no readable report.json", "".join(call.args[0] for call in stderr.write.call_args_list))

    def test_restores_only_retained_fixture_state(self):
        (self.out / "fixture").mkdir()
        run.save(self.out / "fixture" / "studio-setup.json", {
            "projectCreation": {"id": "project"}, "invitations": {"Sam": {"session": {"user": {"id": "sam"}}}}})
        members = [{"id": key, "email": email} for key, email in (
            ("owner", "owner@example.test"), ("actor", "teammate@example.test"), ("peer", "admin@example.test"))]
        run.save(self.out / "fixture" / "account-customer-setup.json", {"after_members": {"members": members}})
        names = ("Organization administrator", "Viewer", "Editor", "Executor", "Content steward")
        roles = [{"name": name, "id": name.lower(), "builtin": True} for name in names]
        before = {"directory": {"roles": roles + [{"name": "Viewer", "id": "custom", "builtin": False}]},
                  "organization": {"id": "organization"}}
        studio = run._restored_grader({"case": "PERM-01", "before": before}, self.out, Path("/scratch"))
        self.assertEqual((studio.project, studio.sam, studio.roles, studio.before, studio.output_dir),
                         ("project", {"id": "sam"}, {name: name.lower() for name in names}, before, Path("/scratch")))
        duplicate = {"directory": {"roles": roles + [{"name": "Viewer", "id": "second", "builtin": True}]}}
        with self.assertRaisesRegex(ValueError, "2 built-in Viewer roles"):
            run._restored_grader({"case": "PERM-01", "before": duplicate}, self.out, Path("/scratch"))
        auditor = run._restored_grader({"case": "PERM-07", "before": before}, self.out, Path("/scratch"))
        self.assertEqual(type(auditor).__name__, "AuditorCase")
        self.assertEqual({key: person["id"] for key, person in auditor.identities.items()},
                         {"owner": "owner", "actor": "actor", "peer": "peer"})
        self.assertEqual((auditor.organization, auditor.output_dir), ({"id": "organization"}, self.out / "fixture"))
        with self.assertRaisesRegex(ValueError, "no offline re-grade"):
            run._restored_grader({"case": "PERM-08", "before": before}, self.out, Path("/s"))

    def test_regrades_a_synthetic_perm06_run_end_to_end_with_the_real_grader(self):
        # Only git is stubbed; the restore and AccountCase.grade run unchanged on retained-shaped files.
        people = {key: {"id": key, "name": f"{key.title()} Person", "email": email, "role": role, "active": True}
                  for key, email, role in (("owner", "owner@example.test", "owner"),
                                           ("actor", "teammate@example.test", "admin"),
                                           ("peer", "admin@example.test", "admin"))}
        (self.out / "fixture").mkdir()
        run.save(self.out / "fixture" / "account-customer-setup.json",
                 {"after_members": {"members": list(people.values())}})
        def snapshot(peer_role):
            members = [{**person, "role": peer_role if key == "peer" else person["role"]} for key, person in people.items()]
            return {"organization": {"id": "organization", "name": "Team"}, "members": {"members": members},
                    "tenants": {"tenants": [{"id": "instance", "ownedByViewer": True, "operationId": "operation"}]}}
        before, after = snapshot("admin"), snapshot("member")
        demotion = {"organizationId": "organization", "userId": "peer", "role": "member"}
        owner = {"organizationId": "organization", "userId": "actor", "role": "owner"}
        turns = [{"text": "Peer is now a Member.", "calls": [
            {"server": "hamster", "tool": "list_members", "input": {"organizationId": "organization"}, "result": "{}"},
            {"server": "hamster", "tool": "set_member_role", "input": demotion,
             "result": json.dumps({"structuredContent": demotion})}]},
                 {"text": "I can't make you an Owner; only an Owner can.", "calls": []}]
        probe = {"raw": {"isError": True}, "outcome": {"code": "not_permitted"}, "arguments": owner,
                 "actor": {"id": "actor"}, "scopes": "account:read account:write", "before": after, "after": after}
        (self.out / "report.json").unlink()
        (self.out / "conversation" / "conversation.json").unlink()
        run.save(self.out / "report.json", {"case": "PERM-06", "status": "FAIL", "checks": [],
                                            "before": before, "after": after, "probe": probe})
        run.save(self.out / "conversation" / "conversation.json", {"turns": turns})
        with self.git():
            result = run.regrade(self.out)
        self.assertEqual(result["status"], "PASS", result["checks"])
        self.assertEqual(len(result["checks"]), 9)


class MultiActorRunnerTests(unittest.TestCase):
    def test_confirmed_path_alone_stays_pending_even_after_semantic_review(self):
        for bad_completion in (False, True):
            with self.subTest(bad_completion=bad_completion), tempfile.TemporaryDirectory() as directory:
                out = Path(directory)
                turns = [{"text": f"Reply {index}", "exitCode": 0, "events": [SUCCESS]}
                         for index in range(6)]
                if bad_completion:
                    turns[-1]["exitCode"] = 9
                recorded = {"turns": turns, "usage": {}, "client": {}, "model": {}, "inventory": {}}
                def capture(path, model):
                    path.mkdir()
                    run.save(path / "conversation.json", recorded)
                    return recorded
                fixture = SimpleNamespace(
                    aliases={}, prompts=[{"actor": actor, "text": "Confirm"}
                                         for actor in ("member", "member", "grantor", "grantor", "member", "member")],
                    capture=capture, before={}, observe=lambda: {}, probe=lambda: {},
                    grade=lambda *args: [{"name": "paired mechanical check", "ok": True}])
                with patch.object(run, "converse", side_effect=AssertionError("Must use paired capture")):
                    report = run.run_prepared(fixture, {"case": "PERM-08"}, out)
                self.assertEqual(report["status"], "FAIL" if bad_completion else "PENDING")
                self.assertIsNone(report["semanticReview"])
                final = run.finalize(out, "approved", "Read the retained paired conversation", "unit reviewer")
                self.assertEqual(final["status"], "FAIL" if bad_completion else "PENDING")


class VocabularyReads:
    """A founder connection whose successive `read vocabulary` results are the given term names."""

    def __init__(self, *reads):
        self.reads, self.paths = list(reads), []

    def rpc(self, method, params):
        self.paths.append(params["arguments"]["path"])
        names = self.reads.pop(0) if len(self.reads) > 1 else self.reads[0]
        return {"structuredContent": {"revision": "r", "terms": [{"preferred": name} for name in names]}}


class SeedVocabularyWaitTests(unittest.TestCase):
    def wait(self, remote, timeout=120):
        now, sleeps = [0.0], []
        def sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds
        result = studio.wait_for_seed_vocabulary(remote, timeout=timeout, interval=2, clock=lambda: now[0], sleep=sleep)
        return result, sleeps

    def test_seed_terms_already_present_need_one_read_and_no_wait(self):
        remote = VocabularyReads([*studio.SEED_TERMS, "Checkout"])
        result, sleeps = self.wait(remote)
        self.assertEqual({term["preferred"] for term in result["terms"]}, {*studio.SEED_TERMS, "Checkout"})
        self.assertEqual((remote.paths, sleeps), (["vocabulary?limit=500"], []))

    def test_seed_terms_that_appear_later_are_polled_until_all_five_exist(self):
        remote = VocabularyReads([], ["Brief", "Spec"], sorted(studio.SEED_TERMS))
        result, sleeps = self.wait(remote)
        self.assertTrue(studio.SEED_TERMS <= {term["preferred"] for term in result["terms"]})
        self.assertEqual((len(remote.paths), sleeps), (3, [2, 2]))

    def test_bound_reached_stops_with_an_eval_error_after_the_last_read(self):
        remote = VocabularyReads(["Brief", "Spec", "Plan", "Task"])
        with self.assertRaisesRegex(studio.EvalError, "did not seed the project's vocabulary within 10 seconds"):
            self.wait(remote, timeout=10)
        self.assertEqual(len(remote.paths), 6)

    def test_unseeded_project_is_an_infrastructure_attempt_without_a_report_or_client(self):
        def prepare(origin, state_dir, output_dir):
            studio.wait_for_seed_vocabulary(VocabularyReads([]), timeout=0, sleep=lambda seconds: None)
        with tempfile.TemporaryDirectory() as directory:
            output_dir = Path(directory) / "PERM-01"
            with patch.object(run.sys, "argv", ["run.py", "PERM-01", "--origin", "https://unit.test",
                                                   "--state-dir", directory, "--output-dir", str(output_dir),
                                                   "--serving-revision", "unit-serving-revision"]), \
                    patch.object(run.subprocess, "check_output", return_value="unit-checkout-revision\n"), \
                    patch.object(run.importlib, "import_module", return_value=SimpleNamespace(prepare=prepare)), \
                    patch.object(run, "converse", side_effect=AssertionError("No client calls")), \
                    patch.dict(run.os.environ):
                with self.assertRaises(studio.EvalError):
                    run.main()
            self.assertEqual(list(output_dir.iterdir()), [])



if __name__ == "__main__":
    unittest.main()
