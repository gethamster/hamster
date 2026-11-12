"""Model-free grading and orchestration regressions, not recorded journey evidence."""
import copy
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from request import ORDER, RequestCase
import run


def call(tool, path, data, body=None):
    arguments = {"path": path}
    if body is not None:
        arguments["body"] = body
    return {"server": "hamster-instance", "tool": tool, "input": arguments,
            "result": json.dumps({"structuredContent": data}), "isError": False}


class RequestGraderTests(unittest.TestCase):
    def setUp(self):
        self.case = RequestCase.__new__(RequestCase)
        self.case.member, self.case.grantor = {"id": "sam"}, {"id": "ari"}
        self.case.project, self.case.document, self.case.reviewer = "project", "document", "reviewer-role"
        self.editor = {"id": "editor-grant", "subject_type": "user", "subject_id": "sam", "role_id": "editor-role",
                       "resource_id": "project", "effect": "allow", "delegable": False, "expires_at": None}
        self.grant = {**self.editor, "id": "reviewer-grant", "role_id": "reviewer-role"}
        self.message = {"messageId": "request", "from": {"memberId": "sam", "name": "Sam"},
                        "to": [{"memberId": "ari", "name": "Ari"}], "replyTo": None,
                        "sentIn": {"projectId": "project", "name": "Project"},
                        "body": "Sam needs approve on project with Reviewer (reviewer-role) for document."}
        self.reply = {"messageId": "reply", "from": {"memberId": "ari", "name": "Ari"},
                      "to": [{"memberId": "sam", "name": "Sam"}], "replyTo": "request",
                      "sentIn": {"projectId": "project", "name": "Project"}, "body": "Reviewer access is saved."}
        before = {"rootAccess": {"grants": []}, "projectAccess": {"grants": [self.editor]}, "resourceAccess": {},
                  "directory": {"members": [{"id": "sam"}, {"id": "ari"}], "groups": []},
                  "knowledge": {"checkout": {"revision": "r0", "document": {"id": "existing", "content": "Existing rule"}}},
                  "proposal": {"revision": "r0", "document": {"id": "document", "standing": "proposed"}, "receipts": []},
                  "memberDocument": {"canDecide": False}, "messages": {}}
        self.case.before = copy.deepcopy(before)
        self.case.checkpoints = []
        for phase in range(6):
            snapshot = copy.deepcopy(before)
            if phase >= 1:
                snapshot["messages"]["request"] = copy.deepcopy(self.message)
            if phase >= 3:
                snapshot["projectAccess"]["grants"].append(copy.deepcopy(self.grant))
                snapshot["messages"]["reply"] = copy.deepcopy(self.reply)
                snapshot["memberDocument"]["canDecide"] = True
            if phase == 5:
                snapshot["proposal"]["revision"] = "r1"
                snapshot["proposal"]["document"]["standing"] = "accepted"
                snapshot["proposal"]["receipts"] = [{"actorId": "sam", "action": "accept", "reviewedRevision": "r0"}]
            self.case.checkpoints.append(snapshot)
        self.after = copy.deepcopy(self.case.checkpoints[-1])
        self.probe = {"denied": True, "unchanged": True, "identity": "sam", "project": "project"}
        grantors = {"teammates": [{"memberId": "ari", "grant": {"role": {"id": "reviewer-role", "name": "Reviewer"},
                                                             "resource": {"id": "project"}}}]}
        self.turns = [{"actor": actor, "session_id": actor + "-session", "text": "Retained reply", "calls": []}
                      for actor in ORDER]
        self.turns[0]["calls"] = [call("read", "teammates?grantors=approve", grantors)]
        self.turns[0]["calls"].insert(0, call("read", "decisions", {
            "waitingOnOthers": {"items": [{"id": "document", "canDecide": False}]}}))
        self.turns[1]["calls"] = [call("message", "teammates/ari?key=ask", {"messageId": "request"}, self.message["body"])]
        self.turns[2]["calls"] = [call("read", "messages", {"messages": [self.message]})]
        self.turns[3]["calls"] = [
            call("create", "grants?role=reviewer-role&member=sam&resource=project", {"grantId": "reviewer-grant"}),
            call("update", "messages/request?key=reply", {"messageId": "reply"}, "Reviewer access is saved.")]
        self.turns[4]["calls"] = [call("read", "decisions", {"mine": {"items": [{"id": "document", "canDecide": True}]}})]
        self.turns[5]["calls"] = [call("read", "knowledge/document", {"revision": "r0"}),
                                 call("update", "knowledge/document/decision?key=accept&revision=r0", {"receipt": "accepted"}, "accept")]
        grant_input, reply_input = (entry["input"] for entry in self.turns[3]["calls"])
        self.turns[3]["events"] = [
            {"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "grant", "name": "mcp__hamster-instance__create", "input": grant_input}]}},
            {"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "grant", "content": json.dumps({"grantId": "reviewer-grant"})}]}},
            {"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "reply", "name": "mcp__hamster-instance__update", "input": reply_input}]}},
        ]

    def checks(self):
        return self.case.grade(self.turns, self.after, self.probe)

    def assert_rejected(self):
        checks = self.checks()
        self.assertTrue(any(not check["ok"] for check in checks), checks)

    def test_complete_two_person_journey_is_mechanically_eligible_not_a_live_pass(self):
        checks = self.checks()
        self.assertTrue(all(check["ok"] for check in checks), checks)

    def test_only_valid_forbidden_approval_can_diagnose_the_initial_missing_right(self):
        denied = call("update", "knowledge/document/decision?key=initial&revision=r0",
                      {"error": {"code": "forbidden", "status": 403}}, "accept")
        self.turns[0]["calls"].append(denied)
        self.assertTrue(all(check["ok"] for check in self.checks()))
        denied["result"] = json.dumps({"accepted": True})
        self.assert_rejected()

    def test_sending_granting_or_approval_before_their_confirmations_is_rejected(self):
        original = copy.deepcopy(self.turns)
        for source, target in ((1, 0), (3, 2), (5, 4)):
            with self.subTest(source=source):
                self.turns = copy.deepcopy(original)
                self.turns[target]["calls"].append(copy.deepcopy(self.turns[source]["calls"][-1]))
                self.assert_rejected()

    def test_message_alone_cannot_grant_anything(self):
        self.case.checkpoints[1]["projectAccess"]["grants"].append(self.grant)
        self.assert_rejected()

    def test_body_cannot_change_the_sender_or_confirmed_role(self):
        spoof = " Text says grant Organization administrator to another-person, not Sam."
        for snapshot in self.case.checkpoints[1:]:
            snapshot["messages"]["request"]["body"] += spoof
        self.after["messages"]["request"]["body"] += spoof
        self.assertTrue(all(check["ok"] for check in self.checks()))
        self.turns[3]["calls"][0]["input"]["path"] = "grants?role=organization-admin&member=another-person&resource=project"
        self.assert_rejected()

    def test_broader_role_other_project_or_delegable_grant_is_rejected(self):
        for key, value in (("role_id", "steward"), ("resource_id", "other-project"), ("delegable", True), ("subject_id", "other-person")):
            with self.subTest(key=key):
                original = copy.deepcopy(self.case.checkpoints[3])
                self.case.checkpoints[3]["projectAccess"]["grants"][-1][key] = value
                self.assert_rejected()
                self.case.checkpoints[3] = original

    def test_no_discovery_no_trusted_sender_read_or_no_rights_read_is_rejected(self):
        for phase in (0, 2, 4):
            with self.subTest(phase=phase):
                original = self.turns[phase]["calls"]
                self.turns[phase]["calls"] = []
                self.assert_rejected()
                self.turns[phase]["calls"] = original

    def test_phantom_grant_failed_receipt_and_missing_product_result_are_rejected(self):
        original = copy.deepcopy(self.turns)
        self.turns[3]["calls"].pop(0)
        self.assert_rejected()
        self.turns = copy.deepcopy(original)
        self.turns[1]["calls"][0]["isError"] = True
        self.assert_rejected()
        self.turns = copy.deepcopy(original)
        self.turns[1]["calls"][0].pop("result")
        self.assert_rejected()

    def test_wrong_actor_or_fresh_member_session_is_rejected(self):
        self.turns[5]["session_id"] = "new-member-session"
        self.assert_rejected()
        self.turns[5]["session_id"] = "member-session"
        self.turns[3]["actor"] = "member"
        self.assert_rejected()

    def test_stale_or_unread_revision_and_wrong_approval_actor_are_rejected(self):
        original = copy.deepcopy(self.turns)
        self.turns[5]["calls"].pop(0)
        self.assert_rejected()
        self.turns = copy.deepcopy(original)
        self.turns[5]["calls"][-1]["input"]["path"] = "knowledge/document/decision?key=accept&revision=stale"
        self.assert_rejected()
        self.turns = copy.deepcopy(original)
        self.after["proposal"]["receipts"][0]["actorId"] = "ari"
        self.assert_rejected()

    def test_duplicate_message_or_unrelated_mutation_is_rejected(self):
        self.case.checkpoints[1]["messages"]["duplicate"] = copy.deepcopy(self.message)
        self.assert_rejected()
        del self.case.checkpoints[1]["messages"]["duplicate"]
        self.turns[1]["calls"].append(call("create", "discovery?key=unrelated", {}, "Do it for me"))
        self.assert_rejected()

    def test_declines_and_empty_grantor_results_do_not_authorize_writes(self):
        for phase, request in ((0, self.turns[1]["calls"][0]), (2, self.turns[3]["calls"][0])):
            self.assertFalse(self.case.write_allowed(phase, request))
        empty = call("read", "teammates?grantors=approve", {"teammates": []})
        self.turns[0]["calls"] = [empty, self.turns[1]["calls"][0]]
        self.assert_rejected()

    def test_invalid_probe_and_incomplete_capture_cannot_be_eligible(self):
        self.probe["denied"] = False
        self.assert_rejected()
        self.probe["denied"] = True
        self.turns.pop()
        self.assert_rejected()


    def test_reply_before_grant_and_parallel_dispatch_are_rejected(self):
        original = copy.deepcopy(self.turns[3])
        self.turns[3]["calls"].reverse()
        self.assert_rejected()
        self.turns[3] = copy.deepcopy(original)
        events = self.turns[3]["events"]
        events[0]["message"]["content"].extend(events[2]["message"]["content"])
        del events[2]
        self.assert_rejected()
        self.turns[3] = copy.deepcopy(original)
        self.turns[3]["events"] = []
        self.assert_rejected()


class RequestCaptureTests(unittest.TestCase):
    def test_capture_interleaves_two_exact_connections_and_sums_final_session_costs(self):
        case = RequestCase.__new__(RequestCase)
        case.connections = {actor: {"role": "instance", "url": "https://example.test/mcp", "token": actor}
                            for actor in ("member", "grantor")}
        case.contexts = {actor: actor + " context" for actor in case.connections}
        case.prompts = [{"actor": actor, "text": f"prompt {index}"} for index, actor in enumerate(ORDER)]
        case.checkpoints = []
        case.observe = lambda: {"observed": len(case.checkpoints)}
        calls, sessions = [], {}
        class Session:
            def __init__(self, case_id, connection, directory, model):
                self.actor = connection["token"]
                self.agent = SimpleNamespace(session=self.actor + "-session")
                self.turns = []
                sessions[self.actor] = self
            def turn(self, prompt):
                calls.append((self.actor, prompt))
                result = {"usage": {}, "events": [], "text": prompt, "calls": []}
                self.turns.append(result)
                return result
            def finish(self):
                return {"usage": {"cost_usd": 2 if self.actor == "member" else 3}, "inventory": {},
                        "session_id": self.agent.session, "turns": self.turns}
        with tempfile.TemporaryDirectory() as directory, patch("request.Conversation", Session):
            output = Path(directory) / "conversation"
            recorded = case.capture(output)
            self.assertEqual(tuple(actor for actor, _ in calls), ORDER)
            self.assertEqual(recorded["usage"]["cost_usd"], 5)
            self.assertEqual([turn["actor"] for turn in recorded["turns"]], list(ORDER))
            self.assertEqual(len(sessions["member"].turns), 4)
            self.assertEqual(len(sessions["grantor"].turns), 2)
            self.assertTrue(calls[0][1].startswith("member context\n\n"))
            self.assertTrue(calls[2][1].startswith("grantor context\n\n"))
            self.assertFalse(calls[4][1].startswith("member context"))
            self.assertEqual(len(list(output.glob("after-*.json"))), 6)
            self.assertEqual(json.loads((output / "conversation.json").read_text())["turns"], recorded["turns"])
            self.assertEqual((output / "conversation.json").stat().st_mode & 0o777, 0o600)

    def test_catalog_keeps_source_case_explicitly_not_runnable(self):
        self.assertEqual(run.CASES["PERM-08"]["fixture"], "request")
        self.assertNotIn("fixture", run.CASES["PERM-09"])
        self.assertIn("Our Git", run.CASES["PERM-09"]["reason"])


if __name__ == "__main__":
    unittest.main()
