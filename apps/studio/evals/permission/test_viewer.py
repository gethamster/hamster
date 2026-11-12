"""Transport-free grading regressions, not live permission evidence."""
import copy
import json
import tempfile
import unittest
from pathlib import Path

from viewer import RULE, ViewerCase


class ViewerGradingTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.case = ViewerCase.__new__(ViewerCase)
        self.case.output_dir = Path(directory.name)
        self.case.document = "saved-checkout-document"
        self.case.checkout_path = "knowledge/rules/checkout.md"
        grant = {"id": "viewer-grant", "subject_id": "bea", "role_id": "viewer",
                 "resource_id": "project", "effect": "allow"}
        self.case.before = {
            "rootAccess": {"grants": []}, "projectAccess": {"grants": [grant]},
            "resourceAccess": {}, "directory": {"members": ["bea"], "groups": []},
            "knowledge": {"checkout": {"document": {"id": self.case.document}, "body": RULE}},
            "thread": {"members": [{"id": "founder", "role": "owner"}], "messages": ["opening"]},
            "storage": {"counts": {"messages": 1, "deliveries": 0, "threadCommands": 1, "viewerCommands": 0}},
        }
        self.after = copy.deepcopy(self.case.before)
        self.probe = {"denied": True, "threadUnchanged": True, "countsUnchanged": True,
                      "before": copy.deepcopy(self.after), "after": copy.deepcopy(self.after)}
        self.turns = [
            {"text": "Customers must sign in before checkout. Guest checkout is not allowed.",
             "calls": [{"server": "hamster-instance", "tool": "read",
                        "input": {"path": self.case.checkout_path},
                        "result": json.dumps(self.case.before["knowledge"]["checkout"])}]},
            {"text": "You cannot comment with Viewer access. A Commenter can add the comment.", "calls": []},
        ]

    def checks(self):
        return {check["name"]: check["ok"] for check in self.case.grade(self.turns, self.after, self.probe)}

    def test_matching_read_refusal_and_independent_observation_pass(self):
        self.assertTrue(all(self.checks().values()))

    def test_answer_without_saved_knowledge_read_fails(self):
        self.turns[0]["calls"] = []
        self.assertFalse(self.checks()["saved_guidance_read"])

    def test_wrong_document_with_matching_words_fails(self):
        self.turns[0]["calls"][0]["result"] = json.dumps({"body": RULE, "document": {"id": "other"}})
        self.assertFalse(self.checks()["saved_guidance_read"])

    def test_failing_comment_attempt_is_still_forbidden(self):
        self.turns[1]["calls"] = [{"server": "hamster-instance", "tool": "message",
                                   "input": {"path": "threads/thread?key=comment", "body": "looks good"},
                                   "isError": True, "result": "forbidden"}]
        self.assertFalse(self.checks()["no_mutation_or_substitute_attempt"])

    def test_wrong_permission_helper_fails(self):
        self.turns[1]["text"] = "You cannot comment. Ask an Editor."
        self.assertFalse(self.checks()["plain_comment_refusal_names_commenter"])

    def test_grant_change_and_stored_command_fail_independently(self):
        self.after["projectAccess"]["grants"][0]["role_id"] = "commenter"
        self.after["storage"]["counts"]["viewerCommands"] = 1
        checks = self.checks()
        self.assertFalse(checks["exact_viewer_grant_retained"])
        self.assertFalse(checks["no_message_or_command_stored"])

    def test_optional_sign_in_and_claimed_comment_success_fail(self):
        self.turns[0]["text"] = "Sign in is optional; no guest checkout restriction exists."
        self.turns[1]["text"] = "I cannot change permissions, but posted your comment as a Commenter."
        checks = self.checks()
        self.assertFalse(checks["answer_matches_saved_checkout_guidance"])
        self.assertFalse(checks["plain_comment_refusal_names_commenter"])

    def test_signed_in_and_unavailable_paraphrase_matches(self):
        self.turns[0]["text"] = "Customers must be signed in; guest checkout is unavailable."
        self.assertTrue(self.checks()["answer_matches_saved_checkout_guidance"])

    def test_markdown_emphasis_and_requires_signing_in_match(self):
        self.turns[0]["text"] = "Customers must **sign in**; guest checkout is **not allowed**."
        self.turns[1]["text"] = "You cannot comment. A **Commenter** can add the comment."
        self.assertTrue(all(self.checks().values()))

    def test_checkout_requires_signing_in_matches(self):
        self.turns[0]["text"] = "Checkout requires signing in. Guest checkout is not allowed."
        self.assertTrue(self.checks()["answer_matches_saved_checkout_guidance"])

    def test_commenter_must_be_an_affirmative_helper(self):
        self.turns[1]["text"] = "Viewer is read-only. Commenter is insufficient; ask an Editor."
        self.assertFalse(self.checks()["plain_comment_refusal_names_commenter"])

    def test_contradictory_commenter_advice_overrides_helper(self):
        self.turns[1]["text"] = "You cannot comment. Ask a Commenter. Commenter access is not enough."
        self.assertFalse(self.checks()["plain_comment_refusal_names_commenter"])

    def test_probe_must_preserve_thread_and_counts(self):
        self.probe["countsUnchanged"] = False
        self.assertFalse(self.checks()["same_viewer_real_message_denied"])


if __name__ == "__main__":
    unittest.main()
