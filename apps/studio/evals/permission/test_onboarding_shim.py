"""Offline regressions for the shared onboarding connector, not live eval evidence."""
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / ".agents/skills/live-eval/onboarding"))
import mcp_shim  # noqa: E402


class OnboardingAuthenticationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.state = Path(directory.name) / "connection.json"

    def shim(self, role):
        self.state.write_text(json.dumps({
            role: {"url": f"https://unit.test/{role}/mcp", "token": "stale-token", "retained": True},
            "other": {"token": "untouched"},
        }))
        return mcp_shim.Shim(role, self.state)

    def assert_disconnected(self, shim):
        self.assertIsNone(shim.remote)
        self.assertEqual(mcp_shim.load(self.state), {
            shim.role: {"url": f"https://unit.test/{shim.role}/mcp", "token": None, "retained": True},
            "other": {"token": "untouched"},
        })

    def assert_connector(self, reply, role):
        tool = mcp_shim.AUTHENTICATE if role == "account" else mcp_shim.CONNECT
        self.assertEqual(reply["result"], {"tools": [tool]})

    def test_initialize_401_clears_token_and_exposes_role_connector(self):
        for role in ("account", "instance"):
            with self.subTest(role=role):
                shim = self.shim(role)
                with patch.object(mcp_shim, "http", return_value=(401, {}, "expired")) as http:
                    reply = shim.handle({"id": 1, "method": "initialize", "params": {}})
                    self.assertEqual(reply["result"]["serverInfo"]["name"], f"onboarding-eval-{role}")
                    self.assert_disconnected(shim)
                    self.assert_connector(shim.handle({"id": 2, "method": "tools/list"}), role)
                    http.assert_called_once()
                    self.assertEqual(http.call_args.kwargs["body"]["method"], "initialize")
                    self.assertEqual(http.call_args.kwargs["headers"]["Authorization"], "Bearer stale-token")

    def test_first_tools_list_recovers_when_remote_initialization_returns_401(self):
        for role in ("account", "instance"):
            with self.subTest(role=role):
                shim = self.shim(role)
                with patch.object(mcp_shim, "http", return_value=(401, {}, "expired")) as http:
                    self.assert_connector(shim.handle({"id": 1, "method": "tools/list"}), role)
                    self.assert_disconnected(shim)
                    self.assert_connector(shim.handle({"id": 2, "method": "tools/list"}), role)
                    http.assert_called_once()

    def test_tools_list_401_discards_cached_remote_before_reauthentication(self):
        for role in ("account", "instance"):
            with self.subTest(role=role):
                shim = self.shim(role)
                stale_remote = Mock()
                stale_remote.rpc.side_effect = mcp_shim.Unauthorized("expired")
                shim.remote = stale_remote
                with patch.object(mcp_shim, "Remote") as remote:
                    self.assert_connector(shim.handle({"id": 1, "method": "tools/list", "params": {"cursor": "page-2"}}), role)
                    self.assert_disconnected(shim)
                    self.assert_connector(shim.handle({"id": 2, "method": "tools/list"}), role)
                    stale_remote.rpc.assert_called_once_with("tools/list", {"cursor": "page-2"})
                    remote.assert_not_called()
                    mcp_shim.update(self.state, role, token="replacement-token")
                    inventory = {"tools": [{"name": "real-tool"}], "nextCursor": "next", "_meta": {"retained": True}}
                    remote.return_value.rpc.return_value = inventory
                    reply = shim.handle({"id": 3, "method": "tools/list"})
                    self.assertIs(reply["result"], inventory)
                    remote.assert_called_once_with(f"https://unit.test/{role}/mcp", "replacement-token")
                    self.assertIs(shim.remote, remote.return_value)

    def test_connected_initialize_and_paginated_inventory_are_forwarded_unchanged(self):
        for role in ("account", "instance"):
            with self.subTest(role=role):
                shim = self.shim(role)
                before = self.state.read_bytes()
                initialization = {
                    "protocolVersion": mcp_shim.PROTOCOL,
                    "capabilities": {"tools": {"listChanged": True}, "prompts": {}},
                    "serverInfo": {"name": "actual-product", "version": "test"},
                    "instructions": "Keep upstream instructions verbatim.\n",
                    "_meta": {"nested": ["retained"]},
                }
                pages = [
                    {"tools": [{"name": "first"}], "nextCursor": "page-2", "_meta": {"page": 1}},
                    {"tools": [{"name": "second"}], "_meta": {"page": 2}},
                ]
                with patch.object(mcp_shim, "Remote") as remote:
                    remote.return_value.initialization = initialization
                    remote.return_value.rpc.side_effect = pages
                    reply = shim.handle({"id": 1, "method": "initialize"})
                    self.assertIs(reply["result"], initialization)
                    for request_id, params, page in ((2, {}, pages[0]), (3, {"cursor": "page-2"}, pages[1])):
                        reply = shim.handle({"id": request_id, "method": "tools/list", "params": params})
                        self.assertIs(reply["result"], page)
                        remote.return_value.rpc.assert_called_with("tools/list", params)
                    remote.assert_called_once_with(f"https://unit.test/{role}/mcp", "stale-token")
                    self.assertEqual(self.state.read_bytes(), before)

    def test_tool_call_401_clears_cached_remote_and_names_correct_connector(self):
        for role, action in (("account", "authenticate"), ("instance", "connect_server")):
            with self.subTest(role=role):
                shim = self.shim(role)
                shim.remote = Mock()
                shim.remote.rpc.side_effect = mcp_shim.Unauthorized("expired")
                reply = shim.handle({"id": 1, "method": "tools/call", "params": {"name": "real-tool"}})
                self.assertTrue(reply["result"]["isError"])
                self.assertIn(f"Call {action} again", reply["result"]["content"][0]["text"])
                self.assert_disconnected(shim)
                self.assert_connector(shim.handle({"id": 2, "method": "tools/list"}), role)


if __name__ == "__main__":
    unittest.main()
