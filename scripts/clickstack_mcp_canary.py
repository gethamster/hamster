#!/usr/bin/env python3
"""Run a private ClickStack MCP canary through an existing loopback port-forward.

Only --bootstrap permits registration and personal-key rotation. Credentials stay
in memory; stdout contains verification metadata, never query rows or access keys.
"""

import argparse
import http.cookiejar
import ipaddress
import json
import os
import re
import stat
import sys
from datetime import datetime
from http.client import HTTPException
from http.cookies import SimpleCookie
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import (
    HTTPCookieProcessor,
    HTTPRedirectHandler,
    ProxyHandler,
    Request,
    build_opener,
)

MAX_RESPONSE = 1024 * 1024
READ_TOOLS = ("clickstack_list_sources", "clickstack_search")


class CanaryError(Exception):
    """Only fixed diagnostic text may be returned to the CLI caller."""


def validate_origin(origin):
    try:
        url = urlsplit(origin)
        host = url.hostname
        loopback = host == "localhost" or ipaddress.ip_address(host).is_loopback
        if (
            url.scheme != "http"
            or not loopback
            or url.username is not None
            or url.password is not None
            or url.path not in ("", "/")
            or url.query
            or url.fragment
            or url.port is None
        ):
            raise ValueError()
    except (ValueError, TypeError):
        raise CanaryError("API origin must be an explicit loopback HTTP port") from None
    return origin.rstrip("/")


def load_config(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        with os.fdopen(fd, "rb") as handle:
            info = os.fstat(handle.fileno())
            if not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o600:
                raise CanaryError(
                    "Config must be a private regular file with mode 0600"
                )
            raw = handle.read(16385)
        if len(raw) > 16384:
            raise ValueError()
        config = json.loads(raw)
        fields = {
            "email",
            "password",
            "observation_id",
            "other_tenant_marker",
            "source_name",
            "start_time",
            "end_time",
        }
        if set(config) != fields or any(
            not isinstance(config[k], str) or not config[k] or len(config[k]) > 1024
            for k in fields
        ):
            raise ValueError()
        if any(
            not re.fullmatch(r"[A-Za-z0-9_.:-]{1,256}", config[key])
            for key in ("observation_id", "other_tenant_marker")
        ):
            raise ValueError()
        if not re.fullmatch(r"[^\s@]+@[^\s@]+\.[^\s@]+", config["email"]):
            raise ValueError()
        start = datetime.fromisoformat(config["start_time"].replace("Z", "+00:00"))
        end = datetime.fromisoformat(config["end_time"].replace("Z", "+00:00"))
        if start.tzinfo is None or end.tzinfo is None or start >= end:
            raise ValueError()
        return config
    except CanaryError:
        raise
    except (OSError, ValueError, TypeError, KeyError):
        raise CanaryError("Cannot read a valid private canary config") from None


def parse_mcp(raw, content_type):
    try:
        if content_type.split(";")[0] == "application/json":
            value = json.loads(raw)
        elif content_type.split(";")[0] == "text/event-stream":
            messages = []
            for event in raw.decode("utf-8").replace("\r\n", "\n").split("\n\n"):
                data = "\n".join(
                    line[5:].lstrip()
                    for line in event.split("\n")
                    if line.startswith("data:")
                )
                if data:
                    messages.append(json.loads(data))
            replies = [
                message
                for message in messages
                if isinstance(message, dict)
                and ("result" in message or "error" in message)
            ]
            if len(replies) != 1:
                raise ValueError()
            value = replies[0]
        else:
            raise ValueError()
        if not isinstance(value, dict) or value.get("jsonrpc") != "2.0":
            raise ValueError()
        return value
    except (ValueError, UnicodeError, TypeError):
        raise CanaryError("Invalid MCP response") from None


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Client:
    def __init__(self, origin):
        self.origin = validate_origin(origin)
        self.host = urlsplit(self.origin).hostname
        self.cookies = http.cookiejar.CookieJar()
        self.opener = build_opener(
            ProxyHandler({}), NoRedirect(), HTTPCookieProcessor(self.cookies)
        )
        self.request_id = 0

    def retain_session(self, headers):
        for value in headers.get_all("Set-Cookie", []):
            try:
                parsed = SimpleCookie()
                parsed.load(value)
                session = parsed.get("connect.sid")
                if session is None:
                    continue
                domain = session["domain"].lstrip(".") or self.host
                if domain != self.host or session["secure"]:
                    raise CanaryError(
                        "Session cookie does not match the private API origin"
                    )
                self.cookies.set_cookie(
                    http.cookiejar.Cookie(
                        version=0,
                        name="connect.sid",
                        value=session.value,
                        port=None,
                        port_specified=False,
                        domain=domain,
                        domain_specified=bool(session["domain"]),
                        domain_initial_dot=False,
                        path="/",
                        path_specified=True,
                        secure=False,
                        expires=None,
                        discard=True,
                        comment=None,
                        comment_url=None,
                        rest={"HttpOnly": None},
                    )
                )
            except (ValueError, TypeError):
                raise CanaryError("Invalid private session cookie") from None

    def request(self, method, path, body=None, key=None):
        headers = {"Accept": "application/json, text/event-stream"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        if key is not None:
            headers["Authorization"] = "Bearer " + key
            headers["MCP-Protocol-Version"] = "2025-03-26"
        # CookieJar's single-label localhost matching differs across Python
        # versions. Send only this same-origin, non-Secure session cookie.
        session = [
            cookie
            for cookie in self.cookies
            if cookie.name == "connect.sid"
            and cookie.domain.lstrip(".") == self.host
            and not cookie.secure
        ]
        if session:
            headers["Cookie"] = "connect.sid=" + session[-1].value
        request = Request(
            self.origin + path,
            data=None if body is None else json.dumps(body).encode(),
            headers=headers,
            method=method,
        )
        try:
            try:
                response = self.opener.open(request, timeout=15)
            except HTTPError as error:
                response = error
            with response:
                self.retain_session(response.headers)
                raw = response.read(MAX_RESPONSE + 1)
                if len(raw) > MAX_RESPONSE:
                    raise CanaryError("Response exceeded the canary limit")
                return response.status, raw, response.headers.get("Content-Type", "")
        except (OSError, URLError, ValueError, HTTPException):
            raise CanaryError("Private API request failed") from None

    def json_request(self, method, path, body=None, expected=200):
        status, raw, _ = self.request(method, path, body)
        if status != expected:
            raise CanaryError("Private API returned an unexpected status")
        try:
            value = json.loads(raw)
            if not isinstance(value, dict):
                raise TypeError()
            return value
        except (ValueError, UnicodeError, TypeError):
            raise CanaryError("Invalid private API response") from None

    def mcp(self, key, method, params, expected=200):
        self.request_id += 1
        payload = {
            "jsonrpc": "2.0",
            "id": self.request_id,
            "method": method,
            "params": params,
        }
        status, raw, content_type = self.request("POST", "/mcp", payload, key)
        if status != expected:
            raise CanaryError("MCP returned an unexpected status")
        if expected != 200:
            return None
        reply = parse_mcp(raw, content_type)
        if (
            reply.get("id") != self.request_id
            or "error" in reply
            or "result" not in reply
        ):
            raise CanaryError("MCP request failed")
        return reply["result"]

    def tool(self, key, name, arguments):
        if name not in READ_TOOLS:
            raise CanaryError("Tool is outside the canary allowlist")
        return self.mcp(key, "tools/call", {"name": name, "arguments": arguments})


def tool_json(result):
    try:
        if result.get("isError"):
            raise ValueError()
        content = result["content"]
        if len(content) != 1 or content[0]["type"] != "text":
            raise ValueError()
        value = json.loads(content[0]["text"])
        if not isinstance(value, dict):
            raise TypeError()
        return value
    except (ValueError, KeyError, TypeError):
        raise CanaryError("Read-only tool failed") from None


def run(origin, config, bootstrap=False):
    client = Client(origin)
    installation = client.json_request("GET", "/installation")
    existing = installation.get("isTeamExisting")
    if existing is False:
        if not bootstrap:
            raise CanaryError("Empty installation requires explicit --bootstrap")
        client.json_request(
            "POST",
            "/register/password",
            {
                "email": config["email"],
                "password": config["password"],
                "confirmPassword": config["password"],
            },
        )
    elif existing is True:
        status, _, _ = client.request(
            "POST",
            "/login/password",
            {"email": config["email"], "password": config["password"]},
        )
        if status != 303:
            raise CanaryError("Operator login failed")
    else:
        raise CanaryError("Invalid installation state")
    me = client.json_request("GET", "/me")
    key = me.get("accessKey")
    if not isinstance(key, str) or not key:
        raise CanaryError("Operator personal key unavailable")
    client.mcp(None, "tools/list", {}, expected=401)
    client.mcp("invalid-canary-access-key", "tools/list", {}, expected=401)
    client.mcp(
        key,
        "initialize",
        {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "system-private-canary", "version": "1"},
        },
    )
    tools = client.mcp(key, "tools/list", {}).get("tools", [])
    names = {tool.get("name") for tool in tools}
    if not set(READ_TOOLS).issubset(names):
        raise CanaryError("Required read-only tools unavailable")
    catalog = tool_json(client.tool(key, "clickstack_list_sources", {}))
    sources = [
        source
        for source in catalog.get("sources", [])
        if source.get("name") == config["source_name"]
    ]
    if len(sources) != 1 or sources[0].get("kind") != "log":
        raise CanaryError("Exactly one authorized log source is required")
    arguments = {
        "sourceId": sources[0]["id"],
        "whereLanguage": "sql",
        "where": "id = '" + config["observation_id"].replace("'", "''") + "'",
        "columns": "id,tenant_id",
        "maxResults": 10,
        "startTime": config["start_time"],
        "endTime": config["end_time"],
    }
    result = tool_json(client.tool(key, "clickstack_search", arguments))
    rows = result.get("result", {}).get("data", [])
    if not isinstance(rows, list) or not any(
        row.get("id") == config["observation_id"] for row in rows
    ):
        raise CanaryError("Expected observation was not visible")
    if config["other_tenant_marker"] in json.dumps(result):
        raise CanaryError("Tenant boundary verification failed")
    other_arguments = {
        **arguments,
        "where": "id = '" + config["other_tenant_marker"].replace("'", "''") + "'",
    }
    other_result = tool_json(client.tool(key, "clickstack_search", other_arguments))
    other_rows = other_result.get("result", {}).get("data")
    if other_rows != []:
        raise CanaryError("Other tenant observation was visible")
    denied = client.tool(
        key, "clickstack_search", {**arguments, "sourceId": "000000000000000000000000"}
    )
    if denied.get("isError") is not True:
        raise CanaryError("Unknown source was not denied")
    rotated = False
    if bootstrap:
        new_key = client.json_request("PATCH", "/me/accessKey").get("newAccessKey")
        if not isinstance(new_key, str) or not new_key or new_key == key:
            raise CanaryError("Personal key rotation failed")
        client.mcp(key, "tools/list", {}, expected=401)
        tool_json(client.tool(new_key, "clickstack_list_sources", {}))
        rotated = True
    return {
        "status": "passed",
        "tools": list(READ_TOOLS),
        "source_name": config["source_name"],
        "matching_rows": len(rows),
        "missing_key_denied": True,
        "invalid_key_denied": True,
        "unknown_source_denied": True,
        "other_tenant_observation_denied": True,
        "key_rotation_verified": rotated,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--api-origin", required=True)
    parser.add_argument(
        "--config",
        type=Path,
        required=True,
        help="Private mode-0600 JSON; credentials never belong in CLI arguments",
    )
    parser.add_argument(
        "--bootstrap",
        action="store_true",
        help="Permit initial operator registration and personal-key rotation",
    )
    args = parser.parse_args()
    try:
        print(
            json.dumps(run(args.api_origin, load_config(args.config), args.bootstrap))
        )
        return 0
    except CanaryError as error:
        print(json.dumps({"status": "failed", "error": str(error)}), file=sys.stderr)
        return 1
    except (KeyError, TypeError, ValueError, AttributeError):
        print(
            json.dumps(
                {"status": "failed", "error": "Invalid private canary response"}
            ),
            file=sys.stderr,
        )
        return 1


if __name__ == "__main__":
    sys.exit(main())
