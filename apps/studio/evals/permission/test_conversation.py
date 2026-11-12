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



if __name__ == "__main__":
    unittest.main()
