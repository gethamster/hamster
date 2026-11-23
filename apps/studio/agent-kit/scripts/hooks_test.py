#!/usr/bin/env python3
"""Run: python3 -I apps/studio/agent-kit/scripts/hooks_test.py"""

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
import build_kit  # noqa: E402
import hooks  # noqa: E402

NOW = dt.datetime(2026, 11, 20, tzinfo=dt.timezone.utc)
URL = "https://foundry.tryhamster.dev/mcp"
OUR_GIT = "https://foundry.tryhamster.dev/git/gethamster/oss-system.git"
SOURCE = {"provider": "our_git", "repositories": [
    {"fullName": "gethamster/oss-system", "repositoryId": "r1", "baseBranch": "main"}]}
CLEARED = ("HAMSTER_OSS_LOCAL_DEV", "SUPABUILD_LOCAL_DEV", "HAMSTER_OSS_MCP_URL",
           "SUPABUILD_MCP_URL", "HAMSTER_OSS_HOME", "IS_SANDBOX", "SYSTEM_AGENT_ROLE",
           "CLAUDE_CONFIG_DIR")


def sh(cwd, *args):
    subprocess.run(args, cwd=cwd, check=True, capture_output=True)


class Base(unittest.TestCase):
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
        self.saved_env = {k: os.environ.pop(k) for k in CLEARED if k in os.environ}
        os.environ["XDG_CONFIG_HOME"] = str(base / "config")
        os.environ["CODEX_HOME"] = str(self.home / ".codex")

    def tearDown(self):
        for key in CLEARED:
            os.environ.pop(key, None)
        os.environ.update(self.saved_env)
        self.tmp.cleanup()

    def run_hook(self, event, client="claude", session="s1", extra_args=(), fetch=None,
                 **payload):
        body = json.dumps({"cwd": str(self.repo), "session_id": session, **payload})
        return hooks.main([event, "--client", client, *extra_args], io.StringIO(body),
                          self.home, NOW, fetch or (lambda origin: None))

    def connect_claude(self):
        (self.home / ".claude.json").write_text(
            json.dumps({"mcpServers": {"foundry": {"type": "http", "url": URL}}})
        )

    def link_project(self, remote=OUR_GIT, source=SOURCE):
        sh(self.repo, "git", "remote", "add", "origin", remote)
        hooks.save_repositories(URL, source, self.home, NOW)

    def write(self, name, text="x"):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def context(self, **kw):
        return self.run_hook("start", **kw)["hookSpecificOutput"]["additionalContext"]


class SwitchOnTest(Base):
    def test_unrelated_repository_is_silent_even_when_connected(self):
        self.connect_claude()
        hooks.save_repositories(URL, SOURCE, self.home, NOW)
        sh(self.repo, "git", "remote", "add", "origin", "git@github.com:someone/else.git")
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        self.assertIsNone(self.run_hook("start"))
        self.assertIsNone(self.run_hook("stop"))
        self.assertFalse((self.repo / ".hamster-oss").exists())

    def test_project_repository_switches_on(self):
        self.connect_claude()
        self.link_project()
        text = self.context()
        self.assertIn("Hamster instance 'foundry'", text)
        self.assertIn("hamster-oss skill", text)
        self.assertNotIn("Supabuild", text)

    def test_github_remotes_match_in_every_form(self):
        source = {"provider": "github", "repositories": [{"fullName": "Acme/Web"}]}
        hooks.save_repositories(URL, source, self.home, NOW)
        for remote in ("https://github.com/acme/web.git", "git@github.com:acme/web.git",
                       "ssh://git@github.com/acme/web", "https://token@github.com/acme/web/"):
            sh(self.repo, "git", "remote", "add", "r", remote)
            on, url, why = hooks.switched_on(self.repo, self.home)
            self.assertEqual((on, url, why), (True, URL, "project"), remote)
            sh(self.repo, "git", "remote", "remove", "r")
        sh(self.repo, "git", "remote", "add", "r", "https://gitlab.com/acme/web.git")
        self.assertFalse(hooks.switched_on(self.repo, self.home)[0])

    def test_remote_key(self):
        self.assertEqual(hooks.remote_key(OUR_GIT),
                         ("foundry.tryhamster.dev", "git/gethamster/oss-system"))
        self.assertEqual(hooks.remote_key("git@github.com:a/b.git"), ("github.com", "a/b"))
        self.assertEqual(hooks.remote_key("ssh://git@host:2222/a/b"), ("host", "a/b"))
        self.assertIsNone(hooks.remote_key("/local/path/repo.git"))
        # An HTTP(S) remote keeps a port that is not the scheme's default.
        self.assertEqual(hooks.remote_key("http://localhost:36765/git/a/b.git"), ("localhost:36765", "git/a/b"))
        self.assertEqual(hooks.remote_key("https://host:443/a/b"), ("host", "a/b"))
        self.assertEqual(hooks.instance_host("http://localhost:36765/mcp"), "localhost:36765")
        self.assertEqual(hooks.instance_host("https://foundry.tryhamster.dev:443/mcp"), "foundry.tryhamster.dev")

    def test_our_git_on_an_instance_port_switches_on(self):
        """A local or self-hosted instance on its own port: its Our Git remotes match."""
        url = "http://localhost:36765/mcp"
        hooks.save_repositories(url, SOURCE, self.home, NOW)
        sh(self.repo, "git", "remote", "add", "origin", "http://localhost:36765/git/gethamster/oss-system.git")
        self.assertEqual(hooks.switched_on(self.repo, self.home), (True, url, "project"))
        sh(self.repo, "git", "remote", "set-url", "origin", "http://localhost:9999/git/gethamster/oss-system.git")
        self.assertFalse(hooks.switched_on(self.repo, self.home)[0])

    def test_on_and_off_files(self):
        self.connect_claude()
        self.write(".hamster-oss/on", "")
        self.assertIsNotNone(self.run_hook("start"))
        # A folder made by hand ignores itself once a session starts, so `on` is never committed.
        self.assertEqual((self.repo / ".hamster-oss/.gitignore").read_text(), "*\n")
        self.link_project()
        self.write(".hamster-oss/off", "")
        self.assertIsNone(self.run_hook("start"))

    def test_old_work_folder_switches_still_count(self):
        self.connect_claude()
        self.write(".supabuild/on", "")
        self.assertIsNotNone(self.run_hook("start"))

    def test_project_hook_switches_on_and_defers_to_the_installed_kit(self):
        self.connect_claude()
        self.assertIsNone(self.run_hook("start"))
        self.assertIsNotNone(self.run_hook("start", extra_args=["--project-hook"]))
        hooks._write_json(hooks.kit_home(self.home) / "installed.json", {"claude": "dev+1"})
        self.assertIsNone(self.run_hook("start", extra_args=["--project-hook"]))
        codex = self.home / ".codex"
        codex.mkdir()
        (codex / "config.toml").write_text(f'[mcp_servers.foundry]\nurl = "{URL}"\n')
        self.assertIsNotNone(self.run_hook("start", client="codex",
                                           extra_args=["--project-hook"]))

    def test_switched_on_without_connection_suggests_setup_and_never_blocks(self):
        self.link_project()
        text = self.context()
        self.assertIn("not connected", text)
        self.assertIn("Never block", text)
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        self.assertIsNone(self.run_hook("stop"))

    def test_the_connected_server_must_be_the_matched_instance(self):
        other = "https://other.tryhamster.dev/mcp"
        (self.home / ".claude.json").write_text(
            json.dumps({"mcpServers": {"other": {"type": "http", "url": other}}}))
        self.link_project()
        self.assertIn("not connected", self.context())

    def test_codex_reads_its_config_toml(self):
        self.link_project()
        codex = self.home / ".codex"
        codex.mkdir()
        (codex / "config.toml").write_text(f'[mcp_servers.foundry]\nurl = "{URL}"\n')
        self.assertIn("'foundry'", self.context(client="codex"))
        self.assertEqual(hooks._toml_servers(f'[mcp_servers.x]\nurl = "{URL}"\n'),
                         [("x", URL)])


class RepositoriesTest(Base):
    def test_repos_saves_and_adds(self):
        result = hooks.main(["repos", "--url", URL + "/"], io.StringIO(json.dumps(SOURCE)),
                            self.home, NOW)
        self.assertEqual(result["repositories"], ["gethamster/oss-system"])
        more = {"provider": "github", "repositories": [{"fullName": "acme/web"}]}
        hooks.main(["repos", "--url", URL, "--add"], io.StringIO(json.dumps(more)),
                   self.home, NOW)
        entry = hooks.load_instances(self.home)[URL]
        self.assertEqual(sorted(r["fullName"] for r in entry["repositories"]),
                         ["acme/web", "gethamster/oss-system"])
        self.assertEqual(entry["repositories"][0]["provider"], "github")

    def test_a_stale_list_asks_for_a_refresh_only_when_not_matched_by_it(self):
        self.connect_claude()
        self.write(".hamster-oss/on", "")
        self.assertIn("repository list on this machine is missing", self.context())
        self.link_project()
        self.assertNotIn("repository list", self.context())


class UpdateTest(Base):
    def test_a_newer_kit_is_offered_once_a_day(self):
        self.connect_claude()
        self.link_project()
        hooks._write_json(hooks.kit_home(self.home) / "installed.json", {"claude": "r1+aaaa"})
        calls = []

        def fetch(origin):
            calls.append(origin)
            return {"version": "r2+bbbb"}

        self.assertIn("newer agent kit (r2+bbbb", self.context(fetch=fetch))
        self.assertEqual(calls, ["https://foundry.tryhamster.dev"])
        # Said once per version, and checked at most once a day.
        self.assertNotIn("newer agent kit", self.context(fetch=fetch))
        self.assertEqual(len(calls), 1)
        # Each client hears it once: Codex has not been told yet.
        hooks._write_json(hooks.kit_home(self.home) / "installed.json",
                          {"claude": "r1+aaaa", "codex": "r1+aaaa"})
        codex = self.home / ".codex"
        codex.mkdir()
        (codex / "config.toml").write_text(f'[mcp_servers.foundry]\nurl = "{URL}"\n')
        self.assertIn("newer agent kit", self.context(client="codex", fetch=fetch))
        self.assertNotIn("newer agent kit", self.context(client="codex", fetch=fetch))

    def test_the_manifest_check_names_its_client(self):
        """Cloudflare in front of hosted instances refuses Python's default User-Agent."""
        import http.server
        import threading
        seen = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append(self.headers.get("User-Agent"))
                body = json.dumps({"version": "r1+aaaa"}).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            got = hooks.fetch_manifest(f"http://127.0.0.1:{server.server_port}")
        finally:
            server.shutdown()
        self.assertEqual(got, {"version": "r1+aaaa"})
        self.assertEqual(seen, ["hamster-oss-agent-kit"])

    def test_a_new_release_with_the_same_kit_files_is_not_an_update(self):
        self.connect_claude()
        self.link_project()
        hooks._write_json(hooks.kit_home(self.home) / "installed.json", {"claude": "r1+aaaa"})
        self.assertNotIn("newer", self.context(fetch=lambda origin: {"version": "r2+aaaa"}))

    def test_the_next_version_is_offered_again(self):
        self.connect_claude()
        self.link_project()
        hooks._write_json(hooks.kit_home(self.home) / "installed.json", {"claude": "r1+aaaa"})
        self.assertIn("newer", self.context(fetch=lambda origin: {"version": "r2+bbbb"}))
        cache = hooks._load_json(hooks.instances_path(self.home))
        cache[URL]["kit"]["checkedAt"] = "2020-01-01T00:00:00+00:00"
        hooks._write_json(hooks.instances_path(self.home), cache)
        self.assertIn("(r3+cccc", self.context(fetch=lambda origin: {"version": "r3+cccc"}))

    def test_a_failed_check_is_silent(self):
        self.connect_claude()
        self.link_project()
        hooks._write_json(hooks.kit_home(self.home) / "installed.json", {"claude": "r1+aaaa"})
        self.assertNotIn("newer", self.context())


class WorkFileTest(Base):
    def setUp(self):
        super().setUp()
        self.connect_claude()
        self.link_project()

    def work_file(self, link="thread: none", folder=".hamster-oss"):
        return self.write(
            f"{folder}/work.md",
            f"# Idea\nscale: feature\n{link}\n\n"
            "## Lessons\n- [ ] unsaved: cargo dev needs a pool checkout\n\n"
            "## Close-out\n- [ ] Change raised for merge\n- [x] Result published\n",
        )

    def test_start_asks_for_overlap_check(self):
        text = self.context()
        self.assertIn("teammate messages", text)
        self.assertIn("instance root says when this sign-in ends", text)
        self.assertIn("overlap check", text)
        self.assertIn(".hamster-oss/work.md", text)

    def test_expired_signin_is_spotted_in_new_and_old_records(self):
        for folder in ("supabuild", "hamster-oss"):
            record = Path(os.environ["XDG_CONFIG_HOME"]) / folder / "signins.json"
            record.parent.mkdir(parents=True, exist_ok=True)
            record.write_text(json.dumps({URL: "2026-10-01T00:00:00Z"}))
            self.assertIn("has expired", self.context())
            self.assertIn("unless the instance root gives a later end", self.context())
            record.write_text(json.dumps({URL: "2026-10-23T00:00:00Z"}))
            self.assertIn("expires in about 2 day", self.context())
            record.unlink()

    def test_signed_in_records_the_connection(self):
        later = NOW - dt.timedelta(days=29)
        hooks.main(["signed-in", "--url", URL + "/"], io.StringIO(""), self.home, later)
        self.assertTrue(
            (Path(os.environ["XDG_CONFIG_HOME"]) / "hamster-oss" / "signins.json").is_file())
        self.assertIn("expires in about 1 day", self.context())

    def test_main_branch_skips_the_thread(self):
        sh(self.repo, "git", "checkout", "-q", "main")
        self.assertIn("skip the thread", self.context())

    def test_stop_nags_once_for_a_feature_without_a_thread(self):
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        first = self.run_hook("stop")
        self.assertEqual(first["decision"], "block")
        self.assertIn("no thread or work file", first["reason"])
        self.assertIn("join the idea's thread", first["reason"])
        self.assertIsNone(self.run_hook("stop"))
        self.assertEqual((self.repo / ".hamster-oss" / ".gitignore").read_text(), "*\n")
        self.assertIsNone(self.run_hook("stop", session="s2", stop_hook_active=True))
        self.assertIsNotNone(self.run_hook("stop", session="s3"))

    def test_small_fix_is_silent(self):
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        self.assertIsNone(self.run_hook("stop"))

    def test_an_old_work_folder_keeps_working(self):
        self.work_file(folder=".supabuild")
        self.write("a.rs")
        self.assertIn("Resume the work file .supabuild/work.md", self.context())
        self.assertIn("1 lesson(s)", self.run_hook("stop")["reason"])
        self.assertFalse((self.repo / ".hamster-oss").exists())

    def test_stop_asks_for_lessons_and_not_close_out_before_push(self):
        self.write("a.rs")
        self.work_file()
        reason = self.run_hook("stop")["reason"]
        self.assertIn("1 lesson(s)", reason)
        self.assertNotIn("close-out", reason)

    def test_stop_asks_for_close_out_once_pushed(self):
        self.work_file()
        self.write("a.rs")
        remote = Path(self.tmp.name) / "remote.git"
        sh(self.tmp.name, "git", "init", "-q", "--bare", str(remote))
        sh(self.repo, "git", "add", "a.rs")
        sh(self.repo, "git", "commit", "-q", "-m", "a")
        sh(self.repo, "git", "remote", "add", "local", str(remote))
        sh(self.repo, "git", "push", "-q", "-u", "local", "feature")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("pushed, but close-out is open: Change raised for merge", reason)
        self.assertNotIn("Result published", reason)

    def test_start_resumes_without_a_thread_and_offers_to_join(self):
        self.work_file()
        text = self.context()
        self.assertIn("thread: none; 1 unsaved lesson(s)", text)
        self.assertIn("offer to join it", text)

    def test_a_session_on_a_thread_publishes_onto_it(self):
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
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.dev/#thread={thread}\n"
            f"change: https://foundry.tryhamster.dev/#releases?change=submission%3Ac1\n{media}\n"
            "## Close-out\n- [x] Branch pushed and raised as a change on the thread\n"
            f"{evidence}- [ ] Lessons saved\n",
        )

    def test_stop_nags_once_for_a_raised_ui_change_without_evidence(self):
        self.raised_work_file()
        self.write("web/src/Page.tsx")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("no evidence is attached", reason)
        self.assertIn("target=change:<changeId>", reason)
        self.assertIsNone(self.run_hook("stop"))
        self.assertIsNotNone(self.run_hook("stop", session="s2"))

    def test_evidence_nag_needs_a_ui_file_a_raise_and_no_evidence(self):
        self.raised_work_file()
        self.write("server/src/lib.rs")
        self.write("web/src/Page.test.tsx")
        self.assertIsNone(self.run_hook("stop"))
        self.raised_work_file(evidence="- [x] Evidence attached to the change\n")
        self.write("web/src/Page.tsx")
        self.assertIsNone(self.run_hook("stop", session="s2"))
        self.write(".hamster-oss/work.md", "# Idea\nscale: feature\nthread: none\nchange: none\n")
        self.assertIsNone(self.run_hook("stop", session="s3"))

    def test_evidence_nag_replaces_the_close_out_line_for_it(self):
        self.raised_work_file()
        self.write("web/src/Page.tsx")
        remote = Path(self.tmp.name) / "remote.git"
        sh(self.tmp.name, "git", "init", "-q", "--bare", str(remote))
        sh(self.repo, "git", "add", "web")
        sh(self.repo, "git", "commit", "-q", "-m", "ui")
        sh(self.repo, "git", "remote", "add", "bare", str(remote))
        sh(self.repo, "git", "push", "-q", "-u", "bare", "feature")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("no evidence is attached", reason)
        self.assertIn("close-out is open: Lessons saved.", reason)

    def test_start_on_a_thread_asks_once_about_media_and_reads_teammates_media(self):
        self.raised_work_file()
        text = self.context()
        self.assertIn("share screenshots on the thread", text)
        self.assertNotIn("what teammates already showed", text)
        self.write(".hamster-oss/media/threads/3895028e-3801-4054-a8bb-3fd5f60b5761.md", "# Media\n")
        self.raised_work_file(media="media: yes")
        text = self.context()
        self.assertIn(".hamster-oss/media/threads/3895028e-3801-4054-a8bb-3fd5f60b5761.md", text)
        self.assertIn("upload it with curl", text)
        self.raised_work_file(media="media: no")
        self.assertNotIn("screenshot", self.context())
        self.raised_work_file(media="media: unavailable")
        self.assertNotIn("screenshot", self.context())

    def test_start_resumes_a_fallback_claim(self):
        self.work_file("claim: https://foundry.tryhamster.dev/#knowledge&doc=c1")
        text = self.context()
        self.assertIn("claim: https://foundry.tryhamster.dev/#knowledge&doc=c1; 1 unsaved", text)
        self.assertIn("refresh it", text)

    def test_opt_out_new_and_old_names(self):
        for key in ("HAMSTER_OSS_LOCAL_DEV", "SUPABUILD_LOCAL_DEV"):
            os.environ[key] = "off"
            self.assertIsNone(self.run_hook("start"), key)
            del os.environ[key]
        self.assertIsNotNone(self.run_hook("start"))

    def test_delivery_signals_silence_both_hooks(self):
        for name in ("a.rs", "b.rs", "c.rs"):
            self.write(name)
        for key, value in (("IS_SANDBOX", "1"), ("SYSTEM_AGENT_ROLE", "delivery")):
            os.environ[key] = value
            self.assertIsNone(self.run_hook("start"), key)
            self.assertIsNone(self.run_hook("start", extra_args=["--project-hook"]), key)
            self.assertIsNone(self.run_hook("stop", session=key), key)
            del os.environ[key]
        self.assertIsNotNone(self.run_hook("start"))

    def test_delivery_markers(self):
        for marker in hooks.DELIVERY_MARKERS:
            self.assertTrue(hooks.in_delivery({}, lambda path, m=marker: path == m), marker)
        self.assertFalse(hooks.in_delivery({}, lambda path: path == "/workspace"))
        self.assertFalse(hooks.in_delivery({"IS_SANDBOX": "0"}, lambda path: False))

    def test_self_hosted_address_new_and_old_names(self):
        url = "https://hamster.example.com/mcp"
        (self.home / ".claude.json").write_text(
            json.dumps({"mcpServers": {"ours": {"type": "http", "url": url}}}))
        self.write(".hamster-oss/on", "")
        self.assertIn("not connected", self.context())
        for key in ("HAMSTER_OSS_MCP_URL", "SUPABUILD_MCP_URL"):
            os.environ[key] = url
            self.assertIn("'ours'", self.context(), key)
            del os.environ[key]


class KitTest(Base):
    def build(self):
        version_dir = hooks.kit_home(self.home) / "pending"
        result = build_kit.main(["--mcp-url", URL, "--release", "r1", "--out", str(version_dir)])
        final = version_dir.parent / result["version"]
        version_dir.rename(final)
        return result["version"], final

    def kit_command(self, kit_dir, *args):
        done = subprocess.run(
            [sys.executable, "-I", str(kit_dir / "scripts" / "hooks.py"), *args],
            capture_output=True, text=True, cwd=self.repo,
            env={**os.environ, "HOME": str(self.home)},
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_build_is_stable_and_fills_in_only_the_instance(self):
        files = build_kit.source_files()
        one = build_kit.bundle(files, build_kit.kit_version(files, "r1"),
                               build_kit.instance(URL))
        two = build_kit.bundle(files, build_kit.kit_version(files, "r1"),
                               build_kit.instance("https://acme.tryhamster.dev/mcp"))
        self.assertEqual(json.loads(one["manifest.json"])["version"],
                         json.loads(two["manifest.json"])["version"])
        self.assertEqual(json.loads(two["instance.json"])["name"], "acme")
        plugin = json.loads(one["claude/plugin/.claude-plugin/plugin.json"])
        self.assertEqual(plugin["name"], "hamster-oss")
        self.assertIn("claude/plugin/skills/hamster-oss/SKILL.md", one)
        self.assertIn("claude/plugin/scripts/hooks.py", one)
        self.assertNotIn("scripts/hooks_test.py", one)
        self.assertNotIn("scripts/build_kit.py", one)
        with self.assertRaises(SystemExit):
            build_kit.instance("https://acme.tryhamster.dev")

    def test_codex_install_doctor_and_uninstall_keep_the_persons_hooks(self):
        version, kit_dir = self.build()
        mine = {"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "mine"}]}]}}
        hooks._write_json(self.home / ".codex" / "hooks.json", mine)
        result = self.kit_command(kit_dir, "install", "--client", "codex")
        self.assertEqual(result["version"], version)
        config = json.loads((self.home / ".codex" / "hooks.json").read_text())
        commands = [h["command"] for g in config["hooks"]["SessionStart"] for h in g["hooks"]]
        self.assertEqual(commands[0], "mine")
        current = hooks.kit_home(self.home) / "current"
        self.assertIn(str(current / "scripts" / "hooks.py"), commands[1])
        self.assertTrue((self.home / ".agents" / "skills" / "hamster-oss" / "SKILL.md").is_file())
        self.assertIn("/hooks", result["next"])
        again = self.kit_command(kit_dir, "install", "--client", "codex")  # again: no duplicates
        self.assertIn("stay approved", again["next"])  # same command: Codex keeps the approval
        config = json.loads((self.home / ".codex" / "hooks.json").read_text())
        self.assertEqual(len(config["hooks"]["SessionStart"]), 2)
        self.assertEqual(len(config["hooks"]["Stop"]), 1)
        report = self.kit_command(kit_dir, "doctor", "--client", "codex")
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["client_setup"], {"skill": True, "hooks": 2})
        self.assertEqual(report["installed"], version)
        self.kit_command(kit_dir, "uninstall", "--client", "codex")
        config = json.loads((self.home / ".codex" / "hooks.json").read_text())
        self.assertEqual(config, mine)
        self.assertFalse((self.home / ".agents" / "skills" / "hamster-oss").exists())

    def test_an_update_keeps_the_version_before_and_removes_older_ones(self):
        base = hooks.kit_home(self.home)
        dirs = []
        for release in ("r1", "r2", "r3"):
            out = base / "pending"
            result = build_kit.main(["--mcp-url", URL, "--release", release, "--out", str(out)])
            out.rename(base / result["version"])
            dirs.append(base / result["version"])
            # Once per client: a second client's install keeps the same version before.
            self.kit_command(dirs[-1], "install", "--client", "codex")
            self.kit_command(dirs[-1], "install", "--client", "codex")
        self.assertEqual([d.exists() for d in dirs], [False, True, True])
        self.assertEqual((base / "current").resolve(), dirs[-1].resolve())

    def test_install_refuses_the_unbuilt_source(self):
        done = subprocess.run(
            [sys.executable, "-I", str(Path(hooks.__file__)), "install", "--client", "codex"],
            capture_output=True, text=True, env={**os.environ, "HOME": str(self.home)})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("not a built kit", done.stderr)

    def test_hook_command_exits_zero_outside_git(self):
        done = subprocess.run(
            [sys.executable, str(Path(hooks.__file__)), "stop"],
            input=json.dumps({"cwd": self.tmp.name}), text=True,
            capture_output=True, cwd=self.tmp.name,
        )
        self.assertEqual((done.returncode, done.stdout), (0, ""))


if __name__ == "__main__":
    unittest.main()
