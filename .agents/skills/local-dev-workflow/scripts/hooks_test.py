#!/usr/bin/env python3
"""Run: python3 -I .agents/skills/local-dev-workflow/scripts/hooks_test.py"""

import datetime as dt
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hooks  # noqa: E402

NOW = dt.datetime(2026, 11, 20, tzinfo=dt.timezone.utc)
URL = "https://foundry.tryhamster.dev/mcp"


def sh(cwd, *args):
    subprocess.run(args, cwd=cwd, check=True, capture_output=True)


class HooksTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        base = Path(self.tmp.name)
        self.home = base / "home"
        self.home.mkdir()
        self.repo = base / "repo"
        self.repo.mkdir()
        sh(self.repo, "git", "init", "-q", "-b", "main")
        sh(self.repo, "git", "config", "user.email", "t@example.com")
        sh(self.repo, "git", "config", "user.name", "t")
        sh(self.repo, "git", "commit", "-q", "--allow-empty", "-m", "init")
        sh(self.repo, "git", "checkout", "-q", "-b", "feature")
        os.environ.pop("SUPABUILD_LOCAL_DEV", None)
        os.environ.pop("SUPABUILD_MCP_URL", None)
        os.environ.pop("IS_SANDBOX", None)
        os.environ.pop("SYSTEM_AGENT_ROLE", None)
        os.environ["XDG_CONFIG_HOME"] = str(base / "config")
        os.environ["CODEX_HOME"] = str(self.home / ".codex")

    def tearDown(self):
        self.tmp.cleanup()

    def run_hook(self, event, client="claude", session="s1", **extra):
        payload = json.dumps({"cwd": str(self.repo), "session_id": session, **extra})
        return hooks.main(
            [event, "--client", client], io.StringIO(payload), self.home, NOW
        )

    def connect_claude(self):
        (self.home / ".claude.json").write_text(
            json.dumps({"mcpServers": {"foundry": {"type": "http", "url": URL}}})
        )

    def write(self, name, text="x"):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def context(self, **kw):
        return self.run_hook("start", **kw)["hookSpecificOutput"]["additionalContext"]

    def test_start_without_connection_suggests_setup_and_never_blocks(self):
        text = self.context()
        self.assertIn("not connected", text)
        self.assertIn("Never block", text)
        self.write("a.rs"), self.write("b.rs"), self.write("c.rs")
        self.assertIsNone(self.run_hook("stop"))

    def test_start_with_claude_connection_asks_for_overlap_check(self):
        self.connect_claude()
        text = self.context()
        self.assertIn("'foundry'", text)
        self.assertIn("teammate messages", text)
        self.assertIn("instance root says when this sign-in ends", text)
        self.assertIn("overlap check", text)

    def test_codex_reads_its_config_toml(self):
        codex = self.home / ".codex"
        codex.mkdir()
        (codex / "config.toml").write_text(f'[mcp_servers.foundry]\nurl = "{URL}"\n')
        self.assertIn("'foundry'", self.context(client="codex"))
        self.assertEqual(hooks._toml_servers(f'[mcp_servers.x]\nurl = "{URL}"\n'),
                         [("x", URL)])

    def test_expired_signin_is_spotted(self):
        self.connect_claude()
        record = Path(os.environ["XDG_CONFIG_HOME"]) / "supabuild" / "signins.json"
        record.parent.mkdir(parents=True)
        record.write_text(json.dumps({URL: "2026-10-01T00:00:00Z"}))
        self.assertIn("has expired", self.context())
        self.assertIn("unless the instance root gives a later end", self.context())
        record.write_text(json.dumps({URL: "2026-10-23T00:00:00Z"}))
        self.assertIn("expires in about 2 day", self.context())

    def test_signed_in_records_the_connection(self):
        self.connect_claude()
        later = NOW - dt.timedelta(days=29)
        hooks.main(["signed-in", "--url", URL + "/"], io.StringIO(""), self.home, later)
        self.assertIn("expires in about 1 day", self.context())

    def test_main_branch_skips_the_thread(self):
        self.connect_claude()
        sh(self.repo, "git", "checkout", "-q", "main")
        self.assertIn("skip the thread", self.context())

    def test_stop_nags_once_for_a_feature_without_a_thread(self):
        self.connect_claude()
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        first = self.run_hook("stop")
        self.assertEqual(first["decision"], "block")
        self.assertIn("no thread or work file", first["reason"])
        self.assertIn("join the idea's thread", first["reason"])
        self.assertNotIn("brief", first["reason"])
        self.assertIsNone(self.run_hook("stop"))
        self.assertEqual((self.repo / ".supabuild" / ".gitignore").read_text(), "*\n")
        self.assertIsNone(self.run_hook("stop", session="s2", stop_hook_active=True))
        self.assertIsNotNone(self.run_hook("stop", session="s3"))

    def test_small_fix_is_silent(self):
        self.connect_claude()
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        self.write(".supabuild/work.md", "# Fix\nscale: small\n")
        self.assertIsNone(self.run_hook("stop"))

    def work_file(self, link="thread: none"):
        return self.write(
            ".supabuild/work.md",
            f"# Idea\nscale: feature\n{link}\n\n"
            "## Lessons\n- [ ] unsaved: cargo dev needs a pool checkout\n\n"
            "## Close-out\n- [ ] Change raised for merge\n- [x] Result published\n",
        )

    def test_stop_asks_for_lessons_and_not_close_out_before_push(self):
        self.connect_claude()
        self.write("a.rs")
        self.work_file()
        reason = self.run_hook("stop")["reason"]
        self.assertIn("1 lesson(s)", reason)
        self.assertNotIn("close-out", reason)

    def test_stop_asks_for_close_out_once_pushed(self):
        self.connect_claude()
        self.work_file()
        self.write("a.rs")
        remote = Path(self.tmp.name) / "remote.git"
        sh(self.tmp.name, "git", "init", "-q", "--bare", str(remote))
        sh(self.repo, "git", "add", "a.rs")
        sh(self.repo, "git", "commit", "-q", "-m", "a")
        sh(self.repo, "git", "remote", "add", "origin", str(remote))
        sh(self.repo, "git", "push", "-q", "-u", "origin", "feature")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("pushed, but close-out is open: Change raised for merge", reason)
        self.assertNotIn("Result published", reason)

    def test_start_resumes_without_a_thread_and_offers_to_join(self):
        self.connect_claude()
        self.work_file()
        text = self.context()
        self.assertIn("thread: none; 1 unsaved lesson(s)", text)
        self.assertIn("offer to join it", text)
        self.assertNotIn("brief", text)

    def test_start_resumes_the_thread_and_lessons(self):
        self.connect_claude()
        self.work_file("thread: https://foundry.tryhamster.dev/#thread=t1")
        text = self.context()
        self.assertIn("thread: https://foundry.tryhamster.dev/#thread=t1; 1 unsaved lesson(s)", text)
        self.assertIn("Read the thread", text)
        self.assertNotIn("claim", text)
        self.assertIn("&thread=<the thread's ID>", text)

    def test_a_session_on_a_thread_publishes_onto_it(self):
        self.connect_claude()
        thread = "3895028e-3801-4054-a8bb-3fd5f60b5761"
        self.work_file(f"thread: https://foundry.tryhamster.dev/#thread={thread}")
        text = self.context()
        self.assertIn(f"create knowledge/<path>?key=<key>&thread={thread}", text)
        self.assertIn("Name the thread in every Discovery ask", text)
        self.write("a.rs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn(f"publish each as its own note on the thread (&thread={thread})", reason)

    def raised_work_file(self, evidence="- [ ] Evidence attached to the change\n", media=""):
        thread = "3895028e-3801-4054-a8bb-3fd5f60b5761"
        return self.write(
            ".supabuild/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.dev/#thread={thread}\n"
            f"change: https://foundry.tryhamster.dev/#releases?change=submission%3Ac1\n{media}\n"
            "## Close-out\n- [x] Branch pushed and raised as a change on the thread\n"
            f"{evidence}- [ ] Lessons saved\n",
        )

    def test_stop_nags_once_for_a_raised_ui_change_without_evidence(self):
        self.connect_claude()
        self.raised_work_file()
        self.write("web/src/Page.tsx")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("no evidence is attached", reason)
        self.assertIn("target=change:<changeId>", reason)
        self.assertIsNone(self.run_hook("stop"))
        self.assertIsNotNone(self.run_hook("stop", session="s2"))

    def test_evidence_nag_needs_a_ui_file_a_raise_and_no_evidence(self):
        self.connect_claude()
        self.raised_work_file()
        self.write("server/src/lib.rs")
        self.write("web/src/Page.test.tsx")
        self.assertIsNone(self.run_hook("stop"))
        self.raised_work_file(evidence="- [x] Evidence attached to the change\n")
        self.write("web/src/Page.tsx")
        self.assertIsNone(self.run_hook("stop", session="s2"))
        self.write(".supabuild/work.md", "# Idea\nscale: feature\nthread: none\nchange: none\n")
        self.assertIsNone(self.run_hook("stop", session="s3"))

    def test_evidence_nag_replaces_the_close_out_line_for_it(self):
        self.connect_claude()
        self.raised_work_file()
        self.write("web/src/Page.tsx")
        remote = Path(self.tmp.name) / "remote.git"
        sh(self.tmp.name, "git", "init", "-q", "--bare", str(remote))
        sh(self.repo, "git", "add", "web")
        sh(self.repo, "git", "commit", "-q", "-m", "ui")
        sh(self.repo, "git", "remote", "add", "origin", str(remote))
        sh(self.repo, "git", "push", "-q", "-u", "origin", "feature")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("no evidence is attached", reason)
        self.assertIn("close-out is open: Lessons saved.", reason)

    def test_start_on_a_thread_asks_once_about_media_and_reads_teammates_media(self):
        self.connect_claude()
        self.raised_work_file()
        text = self.context()
        self.assertIn("share screenshots on the thread", text)
        self.assertNotIn("what teammates already showed", text)
        self.write(".supabuild/media/threads/3895028e-3801-4054-a8bb-3fd5f60b5761.md", "# Media\n")
        self.raised_work_file(media="media: yes")
        text = self.context()
        self.assertIn(".supabuild/media/threads/3895028e-3801-4054-a8bb-3fd5f60b5761.md", text)
        self.assertIn("upload it with curl", text)
        self.raised_work_file(media="media: no")
        self.assertNotIn("screenshot", self.context())
        self.raised_work_file(media="media: unavailable")
        self.assertNotIn("screenshot", self.context())

    def test_start_resumes_a_fallback_claim(self):
        self.connect_claude()
        self.work_file("claim: https://foundry.tryhamster.dev/#knowledge&doc=c1")
        text = self.context()
        self.assertIn("claim: https://foundry.tryhamster.dev/#knowledge&doc=c1; 1 unsaved lesson(s)", text)
        self.assertIn("refresh it", text)

    def test_opt_out(self):
        os.environ["SUPABUILD_LOCAL_DEV"] = "off"
        self.assertIsNone(self.run_hook("start"))

    def test_delivery_signals_silence_both_hooks(self):
        self.connect_claude()
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        for key, value in (("IS_SANDBOX", "1"), ("SYSTEM_AGENT_ROLE", "delivery")):
            os.environ[key] = value
            self.assertIsNone(self.run_hook("start"), key)
            self.assertIsNone(self.run_hook("stop", session=key), key)
            del os.environ[key]
        self.assertIsNotNone(self.run_hook("start"))

    def test_delivery_markers(self):
        for marker in hooks.DELIVERY_MARKERS:
            self.assertTrue(hooks.in_delivery({}, lambda path, m=marker: path == m), marker)
        self.assertFalse(hooks.in_delivery({}, lambda path: path == "/workspace"))
        self.assertFalse(hooks.in_delivery({"IS_SANDBOX": "0"}, lambda path: False))

    def test_hook_command_exits_zero_outside_git(self):
        script = Path(hooks.__file__)
        done = subprocess.run(
            [sys.executable, str(script), "stop"],
            input=json.dumps({"cwd": self.tmp.name}), text=True,
            capture_output=True, cwd=self.tmp.name,
        )
        self.assertEqual((done.returncode, done.stdout), (0, ""))


if __name__ == "__main__":
    unittest.main()
