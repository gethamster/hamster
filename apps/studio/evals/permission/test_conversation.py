"""Transport-free unit regressions; these do not constitute live model evidence."""
import copy
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from conversation import _ExactActorShim, _private_json, _stdio, mcp_shim


class InitializationForwardingTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.state = Path(self.directory.name) / "connection.json"
        self.initialization = {
            "protocolVersion": mcp_shim.PROTOCOL,
            "capabilities": {"tools": {}, "prompts": {}},
            "serverInfo": {"name": "unit-test-product-server", "version": "test"},
            "instructions": "Which tools you see depends on your role.\nKeep these instructions verbatim.\n",
            "_meta": {"nested": {"retained": True}},
        }
        self.requests = []
        self.prompt_result = {"prompts": [{"name": "unit-test-prompt"}]}

    def http(self, method, url, body=None, **kwargs):
        self.requests.append((method, url, copy.deepcopy(body), kwargs))
        if "id" not in body:
            return 202, {}, ""
        if body["method"] == "initialize":
            result = self.initialization
        elif body["method"] == "prompts/list":
            result = self.prompt_result
        else:
            self.fail(f"Unexpected remote method: {body['method']}")
        return 200, {}, json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result})

    def test_connected_endpoints_preserve_initialize_and_forward_advertised_methods(self):
        for role in ("account", "instance"):
            with self.subTest(role=role):
                connection = {role: {"url": f"https://unit.test/{role}/mcp", "token": "exact-member-token"}}
                self.state.write_text(json.dumps(connection))
                before = self.state.read_bytes()
                for shim_class in (mcp_shim.Shim, _ExactActorShim):
                    with self.subTest(shim=shim_class.__name__), patch.object(mcp_shim, "http", side_effect=self.http):
                        self.requests.clear()
                        shim = shim_class(role, self.state)
                        reply = shim.handle({"jsonrpc": "2.0", "id": 7, "method": "initialize", "params": {}})
                        self.assertEqual(reply["result"], self.initialization)
                        self.assertIs(reply["result"], shim.remote.initialization)
                        prompts = shim.handle({"jsonrpc": "2.0", "id": 8, "method": "prompts/list", "params": {"cursor": "first"}})
                        self.assertEqual(prompts["result"], self.prompt_result)
                        self.assertEqual(self.requests[-1][2]["params"], {"cursor": "first"})
                        self.assertEqual([request[2]["method"] for request in self.requests],
                                         ["initialize", "notifications/initialized", "prompts/list"])
                        for method, url, body, kwargs in self.requests:
                            self.assertEqual(url, connection[role]["url"])
                            self.assertEqual(kwargs["headers"]["Authorization"], "Bearer exact-member-token")
                        self.assertEqual(self.state.read_bytes(), before)

    def test_unconnected_onboarding_retains_connector_tools_without_remote_calls(self):
        for role, tool in (("account", "authenticate"), ("instance", "connect_server")):
            with self.subTest(role=role), patch.object(mcp_shim, "Remote") as remote:
                self.state.write_text(json.dumps({role: {"url": f"https://unit.test/{role}/mcp"}}))
                shim = mcp_shim.Shim(role, self.state)
                initialized = shim.handle({"id": 1, "method": "initialize", "params": {}})
                self.assertEqual(initialized["result"]["serverInfo"]["name"], f"onboarding-eval-{role}")
                tools = shim.handle({"id": 2, "method": "tools/list", "params": {}})
                self.assertEqual([entry["name"] for entry in tools["result"]["tools"]], [tool])
                remote.assert_not_called()

    def test_exact_actor_archives_the_initialize_reply_it_forwards_privately(self):
        _private_json(self.state, {"account": {"url": "https://unit.test/account/mcp", "token": "exact-member-token"}})
        request = {"jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {}}
        output = io.StringIO()
        with patch.object(mcp_shim, "http", side_effect=self.http), \
                patch("sys.stdin", io.StringIO(json.dumps(request) + "\n")), patch("sys.stdout", output):
            _stdio(self.state, "account")
        forwarded = json.loads(output.getvalue())
        self.assertEqual(forwarded["result"], self.initialization)
        artifacts = list(self.state.parent.glob("connector-initialize-*.json"))
        self.assertEqual(len(artifacts), 1)
        self.assertEqual(json.loads(artifacts[0].read_text()), {"request": request, "response": forwarded})
        self.assertEqual(artifacts[0].stat().st_mode & 0o777, 0o600)

    def test_exact_actor_unauthorized_never_recovers_or_changes_actor(self):
        for role in ("account", "instance"):
            for method in ("initialize", "tools/list", "tools/call"):
                with self.subTest(role=role, method=method):
                    connection = {role: {"url": f"https://unit.test/{role}/mcp", "token": "expired-exact-actor"}}
                    self.state.write_text(json.dumps(connection))
                    before = self.state.read_bytes()
                    shim = _ExactActorShim(role, self.state)
                    if method != "initialize":
                        with patch.object(mcp_shim, "http", side_effect=self.http):
                            shim.connected()
                    with patch.object(mcp_shim, "http", return_value=(401, {}, "expired exact actor")) as http, \
                            patch.object(mcp_shim, "update", side_effect=AssertionError("No credential mutation")):
                        params = {"name": "read", "arguments": {}} if method == "tools/call" else {}
                        response = shim.handle({"id": 10, "method": method, "params": params})
                    self.assertEqual(http.call_count, 1)
                    self.assertEqual(http.call_args.kwargs["headers"]["Authorization"], "Bearer expired-exact-actor")
                    if method == "tools/call":
                        self.assertTrue(response["result"]["isError"])
                    else:
                        self.assertIn("error", response)
                        self.assertNotIn("result", response)
                    self.assertEqual(self.state.read_bytes(), before)

    def test_exact_actor_tool_listing_preserves_cursor_and_metadata(self):
        self.state.write_text(json.dumps({"account": {"url": "https://unit.test/account/mcp", "token": "exact-actor"}}))
        expected = {"tools": [{"name": "read"}], "nextCursor": "next-page", "_meta": {"retained": True}}
        shim = _ExactActorShim("account", self.state)
        with patch.object(mcp_shim, "http", side_effect=self.http):
            shim.connected()
        with patch.object(shim.remote, "rpc", return_value=expected) as rpc:
            response = shim.handle({"id": 11, "method": "tools/list", "params": {"cursor": "current-page"}})
        self.assertEqual(response["result"], expected)
        rpc.assert_called_once_with("tools/list", {"cursor": "current-page"})



class PersistentConversationTests(unittest.TestCase):
    def test_interleaving_preserves_exact_actor_configs_and_member_resume(self):
        import subprocess
        from conversation import Conversation
        terminal = {"type": "result", "subtype": "success", "is_error": False,
                    "stop_reason": "end_turn", "total_cost_usd": 1}
        process = subprocess.CompletedProcess([], 0, json.dumps(terminal), "")
        with tempfile.TemporaryDirectory() as directory, \
                patch("conversation.mcp_shim.Remote") as remote, \
                patch("conversation.onboarding_eval.subprocess.run", return_value=process) as client:
            remote.return_value.initialization = {"instructions": "Keep actor identity"}
            remote.return_value.rpc.return_value = {"tools": []}
            root = Path(directory)
            member = Conversation("PERM-08", {"role": "instance", "url": "https://example.test/mcp",
                                            "token": "member-only"}, root / "member")
            grantor = Conversation("PERM-08", {"role": "instance", "url": "https://example.test/mcp",
                                             "token": "grantor-only"}, root / "grantor")
            member.turn("Ask for access")
            grantor.turn("Show my messages")
            member.turn("Check my live rights")
            member_record, grantor_record = member.finish(), grantor.finish()
            self.assertNotEqual(member_record["session_id"], grantor_record["session_id"])
            commands = [invocation.args[0] for invocation in client.call_args_list]
            self.assertIn("--session-id", commands[0])
            self.assertIn(member.agent.session, commands[0])
            self.assertIn("--session-id", commands[1])
            self.assertIn(grantor.agent.session, commands[1])
            self.assertIn("--resume", commands[2])
            self.assertIn(member.agent.session, commands[2])
            for actor, token in (("member", "member-only"), ("grantor", "grantor-only")):
                state = root / actor / "connection.json"
                self.assertEqual(json.loads(state.read_text())["instance"]["token"], token)
                self.assertEqual(state.stat().st_mode & 0o777, 0o600)
                config = json.loads((root / actor / "mcp.json").read_text())
                self.assertEqual(list(config["mcpServers"]), ["hamster-instance"])
                self.assertIn(str(state.resolve()), config["mcpServers"]["hamster-instance"]["args"])
            self.assertEqual(len(member_record["turns"]), 2)
            self.assertEqual(len(grantor_record["turns"]), 1)
            self.assertTrue(all(turn["completion"]["ok"] for turn in member_record["turns"]))


if __name__ == "__main__":
    unittest.main()


class CompletionTests(unittest.TestCase):
    """A turn completes only with a successful result; a client's trailing notices are not the turn."""

    def turn(self, *events, exit_code=0):
        return {"exitCode": exit_code, "events": list(events)}

    def test_result_then_client_system_notice_completes(self):
        from conversation import completion
        result = {"type": "result", "subtype": "success", "is_error": False, "stop_reason": "end_turn"}
        done = completion(self.turn({"type": "assistant"}, result, {"type": "system", "subtype": "session_state_changed"}))
        self.assertTrue(done["ok"])
        self.assertEqual(done["terminalResult"], result)

    def test_no_result_or_a_failed_one_does_not_complete(self):
        from conversation import completion
        self.assertFalse(completion(self.turn({"type": "assistant"}, {"type": "system"}))["ok"])
        failed = {"type": "result", "subtype": "error_during_execution", "is_error": True, "stop_reason": None}
        self.assertFalse(completion(self.turn(failed, {"type": "system"}))["ok"])
        ok = {"type": "result", "subtype": "success", "is_error": False, "stop_reason": "end_turn"}
        self.assertFalse(completion(self.turn(ok, {"type": "assistant"}))["ok"])
        self.assertFalse(completion(self.turn(ok, exit_code=1))["ok"])
