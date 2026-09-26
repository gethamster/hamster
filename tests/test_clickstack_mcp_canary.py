import importlib.util
import json
import tempfile
import threading
import unittest
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MODULE = Path(__file__).resolve().parents[1] / "scripts/clickstack_mcp_canary.py"


class ModuleMixin:
    def module(self):
        spec = importlib.util.spec_from_file_location("canary", MODULE)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module


class ClickStackCanaryTests(ModuleMixin, unittest.TestCase):
    def test_transport_only_accepts_loopback_origins(self):
        module = self.module()
        for url in [
            "http://localhost:8000",
            "http://127.2.3.4:1234",
            "http://[::1]:8000",
        ]:
            self.assertEqual(module.validate_origin(url), url)
        for url in [
            "https://example.com",
            "http://10.0.0.1",
            "http://user@localhost",
            "http://localhost/path",
            "http://localhost?secret=x",
            "http://localhost#x",
        ]:
            with self.assertRaises(module.CanaryError):
                module.validate_origin(url)

    def test_json_and_sse_response_parser(self):
        module = self.module()
        self.assertEqual(
            module.parse_mcp(
                b'{"jsonrpc":"2.0","id":1,"result":{}}', "application/json"
            ),
            {"jsonrpc": "2.0", "id": 1, "result": {}},
        )
        self.assertEqual(
            module.parse_mcp(
                b'event: message\ndata: {"jsonrpc":"2.0","id":1,"result":{}}\n\n',
                "text/event-stream",
            )["id"],
            1,
        )
        with self.assertRaises(module.CanaryError):
            module.parse_mcp(b"secret", "text/plain")


@contextmanager
def api_fixture(existing=False, cross_tenant=False, sse=False):
    state = {
        "existing": existing,
        "key": "private-key-original",
        "writes": [],
        "calls": [],
        "cross_tenant": cross_tenant,
    }

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send(self, status, value, headers=None):
            raw = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            if headers:
                for key, header_value in headers.items():
                    self.send_header(key, header_value)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            if self.path == "/oversized":
                return self.send(
                    200, {"payload": "x" * (1024 * 1024), "secret": "never-print"}
                )
            if self.path == "/installation":
                return self.send(200, {"isTeamExisting": state["existing"]})
            if (
                self.path == "/me"
                and self.headers.get("Cookie") == "connect.sid=private-cookie"
            ):
                return self.send(200, {"accessKey": state["key"]})
            self.send(401, {})

        def do_POST(self):
            body = json.loads(
                self.rfile.read(int(self.headers.get("Content-Length", 0)))
            )
            if self.path == "/register/password":
                state["writes"].append("register")
                state["existing"] = True
                return self.send(
                    200,
                    {"status": "success"},
                    {
                        "Set-Cookie": "connect.sid=private-cookie; Domain=localhost; HttpOnly; Path=/; SameSite=Lax"
                    },
                )
            if self.path == "/login/password":
                state["writes"].append("login")
                return self.send(
                    303,
                    {},
                    {
                        "Location": "http://must-not-follow.invalid/",
                        "Set-Cookie": "connect.sid=private-cookie; Domain=localhost; HttpOnly; Path=/; SameSite=Lax",
                    },
                )
            if self.path != "/mcp":
                return self.send(404, {})
            if self.headers.get("Authorization") != "Bearer " + state["key"]:
                return self.send(401, {"sensitive": "do-not-print"})
            state["calls"].append(body)
            method = body["method"]
            params = body["params"]
            if method == "initialize":
                result = {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "serverInfo": {"name": "fixture", "version": "1"},
                }
            elif method == "tools/list":
                result = {
                    "tools": [
                        {"name": "clickstack_list_sources"},
                        {"name": "clickstack_search"},
                        {"name": "write_tool"},
                    ]
                }
            elif params["name"] == "clickstack_list_sources":
                result = {
                    "content": [
                        {
                            "type": "text",
                            "text": json.dumps(
                                {
                                    "sources": [
                                        {
                                            "id": "source-a",
                                            "name": "Signals",
                                            "kind": "log",
                                        }
                                    ],
                                    "connections": [],
                                }
                            ),
                        }
                    ]
                }
            else:
                arguments = params["arguments"]
                if arguments["sourceId"] == "000000000000000000000000":
                    result = {
                        "isError": True,
                        "content": [{"type": "text", "text": "no source"}],
                    }
                else:
                    rows = (
                        []
                        if arguments["where"] == "id = 'other-observation'"
                        else [{"id": "known-observation", "tenant_id": "tenant-a"}]
                    )
                    if state["cross_tenant"]:
                        rows.append(
                            {"id": "other-observation", "tenant_id": "tenant-b"}
                        )
                    result = {
                        "content": [
                            {
                                "type": "text",
                                "text": json.dumps({"result": {"data": rows}}),
                            }
                        ]
                    }
            reply = {"jsonrpc": "2.0", "id": body["id"], "result": result}
            if not sse:
                return self.send(200, reply)
            raw = ("event: message\ndata: " + json.dumps(reply) + "\n\n").encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_PATCH(self):
            state["writes"].append("rotate")
            state["key"] = "private-key-rotated"
            self.send(200, {"newAccessKey": state["key"]})

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield "http://localhost:" + str(server.server_port), state
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def config():
    return {
        "email": "canary@example.invalid",
        "password": "NeverPrintSecretPass123!",
        "observation_id": "known-observation",
        "other_tenant_marker": "other-observation",
        "source_name": "Signals",
        "start_time": "2026-09-26T00:00:00Z",
        "end_time": "2026-09-27T00:00:00Z",
    }


class ClickStackWorkflowTests(ModuleMixin, unittest.TestCase):
    def test_bootstrap_queries_and_key_revocation_without_secret_output(self):
        module = self.module()
        for sse in [False, True]:
            with api_fixture(sse=sse) as (origin, state):
                result = module.run(origin, config(), bootstrap=True)
                self.assertEqual(result["status"], "passed")
                self.assertTrue(result["key_rotation_verified"])
                self.assertEqual(state["writes"], ["register", "rotate"])
                self.assertNotIn("private-key", json.dumps(result))
                self.assertNotIn("private-cookie", json.dumps(result))
                self.assertNotIn(config()["password"], json.dumps(result))
                self.assertTrue(
                    all(
                        call["params"]["name"] in module.READ_TOOLS
                        for call in state["calls"]
                        if call["method"] == "tools/call"
                    )
                )
                searches = [
                    call["params"]["arguments"]
                    for call in state["calls"]
                    if call["method"] == "tools/call"
                    and call["params"]["name"] == "clickstack_search"
                ]
                self.assertEqual(searches[0]["where"], "id = 'known-observation'")
                self.assertEqual(searches[0]["columns"], "id,tenant_id")
                self.assertEqual(searches[0]["maxResults"], 10)
                self.assertTrue(
                    any(
                        search["where"] == "id = 'other-observation'"
                        for search in searches
                    )
                )

    def test_registration_requires_explicit_bootstrap(self):
        module = self.module()
        with api_fixture() as (origin, state):
            with self.assertRaises(module.CanaryError):
                module.run(origin, config())
            self.assertEqual(state["writes"], [])

    def test_existing_login_does_not_follow_redirect_or_rotate_without_flag(self):
        module = self.module()
        with api_fixture(existing=True) as (origin, state):
            result = module.run(origin, config())
            self.assertEqual(state["writes"], ["login"])
            self.assertFalse(result["key_rotation_verified"])

    def test_cross_tenant_result_fails_without_disclosing_marker(self):
        module = self.module()
        with api_fixture(cross_tenant=True) as (origin, _):
            with self.assertRaises(module.CanaryError) as error:
                module.run(origin, config(), bootstrap=True)
            self.assertNotIn("other-observation", str(error.exception))

    def test_config_requires_private_file_and_does_not_expose_path(self):
        module = self.module()
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "operator.json"
            path.write_text(json.dumps(config()))
            path.chmod(0o644)
            with self.assertRaises(module.CanaryError):
                module.load_config(path)
            path.chmod(0o600)
            self.assertEqual(module.load_config(path), config())
            link = Path(temp) / "link"
            link.symlink_to(path)
            with self.assertRaises(module.CanaryError):
                module.load_config(link)
            path.write_text("{password:NeverPrintSecret}")
            with self.assertRaises(module.CanaryError) as error:
                module.load_config(path)
            self.assertNotIn("NeverPrintSecret", str(error.exception))

    def test_response_body_is_bounded_before_json_parsing(self):
        module = self.module()
        with api_fixture() as (origin, _):
            with self.assertRaises(module.CanaryError) as error:
                module.Client(origin).request("GET", "/oversized")
            self.assertNotIn("never-print", str(error.exception))

    def test_bad_sse_data_has_fixed_error(self):
        module = self.module()
        for raw in [
            b"data: secret-token\n\n",
            b'data: {"jsonrpc":"2.0","id":1,"result":{}}\n\ndata: {"jsonrpc":"2.0","id":2,"result":{}}\n\n',
        ]:
            with self.assertRaises(module.CanaryError) as error:
                module.parse_mcp(raw, "text/event-stream")
            self.assertNotIn("secret-token", str(error.exception))
