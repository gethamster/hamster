#!/usr/bin/env python3
"""Run: python3 -I apps/studio/agent-kit/scripts/hooks_test.py"""

import datetime as dt
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_kit  # noqa: E402
import git_credential  # noqa: E402
import design  # noqa: E402
import hooks  # noqa: E402

NOW = dt.datetime(2026, 11, 20, tzinfo=dt.timezone.utc)
URL = "https://foundry.tryhamster.com/mcp"
OUR_GIT = "https://foundry.tryhamster.com/git/gethamster/oss-system.git"
SOURCE = {"provider": "our_git", "repositories": [
    {"fullName": "gethamster/oss-system", "repositoryId": "r1", "baseBranch": "main",
     "cloneUrl": OUR_GIT}]}
CLEARED = ("HAMSTER_OSS_LOCAL_DEV", "SUPABUILD_LOCAL_DEV", "HAMSTER_OSS_MCP_URL",
           "SUPABUILD_MCP_URL", "HAMSTER_OSS_HOME", "IS_SANDBOX", "SYSTEM_AGENT_ROLE",
           "CLAUDE_CONFIG_DIR", "HAMSTER_OSS_GIT_NO_BROWSER", "PI_CODING_AGENT_DIR")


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
        # Git config and the Git token stay in the test's home: never the person's own.
        self.saved_git = {k: os.environ.get(k) for k in ("GIT_CONFIG_GLOBAL", "HAMSTER_OSS_GIT_STORE")}
        os.environ["GIT_CONFIG_GLOBAL"] = str(self.home / ".gitconfig")
        os.environ["HAMSTER_OSS_GIT_STORE"] = "file"
        sh(self.repo, "git", "init", "-q", "-b", "main")
        sh(self.repo, "git", "config", "user.email", "t@example.com")
        sh(self.repo, "git", "config", "user.name", "t")
        sh(self.repo, "git", "commit", "-q", "--allow-empty", "-m", "init")
        sh(self.repo, "git", "checkout", "-q", "-b", "feature")
        self.saved_env = {k: os.environ.pop(k) for k in CLEARED if k in os.environ}
        os.environ["XDG_CONFIG_HOME"] = str(base / "config")
        os.environ["CODEX_HOME"] = str(self.home / ".codex")
        # The kit's Git token store and state stay in the test's home too.
        os.environ["HAMSTER_OSS_HOME"] = str(self.home / ".hamster-oss")

    def tearDown(self):
        for key in CLEARED:
            os.environ.pop(key, None)
        os.environ.update(self.saved_env)
        for key, value in self.saved_git.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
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

    def test_clean_install_with_empty_repositories_nudges_until_populated(self):
        self.connect_claude()
        hooks._write_json(
            hooks.instances_path(self.home),
            {URL: {"name": "foundry", "kit": {"installed": "dev+1"}}},
        )
        sh(self.repo, "git", "remote", "add", "origin", "git@github.com:someone/else.git")
        # Clean install with no saved repositories breaks the deadlock via a one-line nudge.
        text = self.context()
        self.assertIn("read source", text)
        self.assertIn(f"repos --url {URL}", text)
        # Edit gate and stop hook stay silent until the repo is confirmed as a project repo.
        self.assertIsNone(self.run_hook("pre", tool_name="Edit", tool_input={"file_path": "a.rs"}))
        self.assertIsNone(self.run_hook("stop"))
        # Explicit opt-out still silences start_context.
        self.write(".hamster-oss/off", "")
        self.assertIsNone(self.run_hook("start"))
        (self.repo / ".hamster-oss" / "off").unlink()
        # Once repositories are populated, unrelated git repos are completely silent again.
        hooks.save_repositories(URL, SOURCE, self.home, NOW)
        self.assertIsNone(self.run_hook("start"))
        # Saving an empty list with refreshedAt also stays silent (no infinite nudge loop).
        hooks.save_repositories(URL, {"provider": "our_git", "repositories": []}, self.home, NOW)
        self.assertIsNone(self.run_hook("start"))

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

    def test_recognizes_foundry_without_trusting_other_com_hosts(self):
        matches = hooks.instance_matcher([])
        self.assertTrue(matches("https://foundry.tryhamster.com/mcp"))
        self.assertTrue(matches("https://example.tryhamster.dev/mcp"))
        self.assertFalse(matches("https://other.tryhamster.com/mcp"))
        self.assertFalse(matches("https://foundry.tryhamster.com.example.org/mcp"))

    def test_remote_key(self):
        self.assertEqual(hooks.remote_key(OUR_GIT),
                         ("foundry.tryhamster.com", "git/gethamster/oss-system"))
        self.assertEqual(hooks.remote_key("git@github.com:a/b.git"), ("github.com", "a/b"))
        self.assertEqual(hooks.remote_key("ssh://git@host:2222/a/b"), ("host", "a/b"))
        self.assertIsNone(hooks.remote_key("/local/path/repo.git"))
        # An HTTP(S) remote keeps a port that is not the scheme's default.
        self.assertEqual(hooks.remote_key("http://localhost:36765/git/a/b.git"), ("localhost:36765", "git/a/b"))
        self.assertEqual(hooks.remote_key("https://host:443/a/b"), ("host", "a/b"))
        self.assertEqual(hooks.instance_host("http://localhost:36765/mcp"), "localhost:36765")
        self.assertEqual(hooks.instance_host("https://foundry.tryhamster.com:443/mcp"), "foundry.tryhamster.com")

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
        self.assertIsNone(self.run_hook("start", extra_args=["--project-hook"]))
        sh(self.repo, "git", "remote", "add", "github", "https://github.com/gethamster/hamster.git")
        self.assertIsNone(self.run_hook("start", extra_args=["--project-hook"]))
        sh(self.repo, "git", "remote", "add", "origin", OUR_GIT)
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


class EditGateTest(Base):
    """Join before code (decision 144ffc24, rule 6): an edit waits for a join or 'scale: small'."""

    def setUp(self):
        super().setUp()
        self.connect_claude()
        self.link_project()

    def edit(self, client="claude", **call):
        return self.run_hook("pre", client=client, **call)

    def denied(self, result):
        self.assertIsNotNone(result)
        text = json.dumps(result)
        self.assertIn("threads/overlaps", text)
        self.assertIn("scale: small", text)
        return result

    def test_claude_edit_is_refused_until_the_session_joins(self):
        call = {"tool_name": "Edit", "tool_input": {"file_path": str(self.repo / "src/app.rs")}}
        refused = self.denied(self.edit(**call))
        self.assertEqual(refused["hookSpecificOutput"]["permissionDecision"], "deny")
        self.write(".hamster-oss/work.md", "# Idea\nscale: feature\nthread: t\njoined: yes\n")
        self.assertIsNone(self.edit(**call))

    def test_before_edit_matches_only_the_file_and_other_threads_once(self):
        from unittest.mock import patch
        own = "10000000-0000-0000-0000-000000000000"
        self.write(".hamster-oss/work.md", f"# Idea\nthread: {own}\njoined: yes\n")
        data = {"changes": [
            {"threadId": own, "title": "Own work", "files": ["src/a.rs"]},
            {"threadId": "b", "title": "Folder", "files": ["src/b.rs"]},
            {"threadId": "c", "title": "Other work", "files": ["src/a.rs"],
             "progress": "Updating prices"},
        ]}
        call = {"tool_name": "Edit", "tool_input": {"file_path": str(self.repo / "src/a.rs")}}
        with patch.object(hooks, "stored_git_token", return_value="fixture"), \
                patch.object(hooks.urllib.request, "urlopen",
                             return_value=io.StringIO(json.dumps(data))) as fetch:
            hint = self.edit(**call)["hookSpecificOutput"]["additionalContext"]
            self.assertIn("Updating prices", hint)
            self.assertNotIn("Own work", hint)
            self.assertNotIn("Folder", hint)
            self.assertIsNone(self.edit(**call))
            self.assertEqual(fetch.call_count, 1)
            self.assertNotIn("a.rs", fetch.call_args.args[0].full_url)

    def test_outside_symlink_does_not_hide_other_files_in_a_patch(self):
        self.write(".hamster-oss/work.md", "# Small fix\nscale: small\n")
        (self.repo / "elsewhere").symlink_to(self.home, target_is_directory=True)
        changes = [{"threadId": "other", "files": ["src/lib.rs"], "title": "Pricing"}]
        with mock.patch.object(hooks, "stored_git_token", return_value="fixture"), \
                mock.patch.object(hooks.urllib.request, "urlopen",
                                  return_value=io.StringIO(json.dumps({"changes": changes}))):
            hint = self.edit(tool_name="apply_patch", tool_input={
                "filePaths": ["elsewhere/private", "../other", "src/lib.rs"]})
        self.assertIn("Pricing", str(hint))
        self.assertNotIn("private", str(hint))

    def test_github_signed_in_read_reaches_first_edit_without_git_credentials(self):
        self.write(".hamster-oss/work.md", "# Small fix\nscale: small\n")
        sh(self.repo, "git", "remote", "set-url", "origin", "git@github.com:acme/app.git")
        hooks.save_repositories(URL, {"provider": "github", "repositories": [
            {"fullName": "acme/app"}]}, self.home, NOW)
        path = "changes?openFiles=acme%2Fapp"
        self.assertIn(path, self.context())
        row = {"provider": "github", "repository": "acme/app", "title": "Price review",
               "progress": "Updating cents", "files": ["src/app.rs"], "threadId": None,
               "studioUrl": URL[:-4] + "/projects/p/changes/github:9:1"}
        reply = {"openFiles": "acme/app", "changes": [row, {**row, "title": "Unrelated",
                                                           "files": ["src/other.rs"]}]}
        request = {"tool_input": {"path": path}, "tool_response": {
            "content": [{"type": "text", "text": json.dumps(reply)}]}}
        edit = {"tool_name": "Edit", "tool_input": {"file_path": "src/app.rs"}}
        with mock.patch.object(hooks, "stored_git_token", side_effect=AssertionError) as token:
            self.run_hook("post", tool_name="mcp__another__read", **request)
            self.assertIn(path, str(self.edit(**edit)))
            self.run_hook("post", tool_name="mcp__foundry__read", **request)
            hint = str(self.edit(**edit))
            self.assertIn("Price review", hint)
            self.assertIn("Updating cents", hint)
            self.assertNotIn("Unrelated", hint)
            self.assertIsNone(self.edit(**edit))
            self.assertIn(path, str(self.edit(session="s2", **edit)))
            self.run_hook("post", tool_name="mcp__foundry__read",
                          tool_input={"path": path}, tool_response={"isError": True})
            self.assertIn(path, str(self.edit(tool_name="Edit", tool_input={"file_path": "src/b.rs"})))
            token.assert_not_called()

    def test_a_small_fix_is_never_refused(self):
        self.write(".hamster-oss/work.md", "# Typo\nscale: small\n")
        self.assertIsNone(self.edit(tool_name="Write", tool_input={"file_path": "README.md"}))

    def only_remote(self, url):
        """Leaves one remote, origin, at `url`, so the repository is judged on that alone."""
        subprocess.run(["git", "-C", str(self.repo), "remote", "remove", "origin"],
                       capture_output=True)
        sh(self.repo, "git", "remote", "add", "origin", url)

    def test_project_hook_stays_quiet_in_a_github_only_clone(self):
        """The reported harm was an edit refused in a clone that is not an Our Git checkout."""
        self.only_remote("https://github.com/gethamster/hamster.git")
        self.assertIsNone(self.edit(tool_name="Edit",
                                    tool_input={"file_path": str(self.repo / "src/app.rs")},
                                    extra_args=["--project-hook"]),
                          "GitHub-only clone")

    def test_a_remote_that_merely_contains_git_stays_quiet(self):
        """A host whose path holds git/ is not an instance's Our Git: /git/<owner>/<name> is."""
        for url in ("https://git.example.org/git/hamster.git",
                    "https://git.example.org/git/acme/hamster/extra.git"):
            self.only_remote(url)
            self.assertFalse(hooks.switched_on(self.repo, self.home, project_hook=True)[0], url)

    def test_the_work_file_itself_can_always_be_written(self):
        for path in (".hamster-oss/work.md", str(self.repo / ".hamster-oss" / "work.md")):
            self.assertIsNone(self.edit(tool_name="Write", tool_input={"file_path": path}))

    def test_a_file_outside_the_checkout_is_not_gated(self):
        self.assertIsNone(self.edit(tool_name="Write", tool_input={"file_path": "/tmp/scratch.txt"}))

    def test_codex_patch_names_its_files(self):
        patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-a\n+b\n*** End Patch\n"
        refused = self.denied(self.edit("codex", tool_name="apply_patch",
                                        tool_input={"command": patch}))
        self.assertEqual(refused["hookSpecificOutput"]["permissionDecision"], "deny")
        only_work = "*** Begin Patch\n*** Add File: .hamster-oss/work.md\n+scale: small\n*** End Patch\n"
        self.assertIsNone(self.edit("codex", tool_name="apply_patch",
                                    tool_input={"command": only_work}))

    def test_omp_addresses_do_not_hide_repository_files(self):
        root = self.repo
        encoded = str(root / "src/a.ts").replace("src", "%73rc")
        for path in (f"file://{root}/src/a.ts", f"FILE://{root}/src/a.ts", f"file://{encoded}",
                     f"file://{root}/src%2Fa.ts", "x://../src/a.ts", "X://../src/a.ts",
                     "src/x://../../a.ts", "local://../src/a.ts", "local://%2e%2e/src/a.ts",
                     "conflict://1", "vault://note.md"):
            for tool_input in ({"filePaths": [path]}, {"filePaths": ["local://note.md", path]},
                               {"command": f"*** Update File: {path}\n@@\n-a\n+b\n"}):
                with self.subTest(tool_input=tool_input):
                    self.denied(self.edit("omp", tool_name="apply_patch", tool_input=tool_input))
        for path in ("local://note.md", "LOCAL://note.md", "xd://lsp", "file:///tmp/scratch.txt",
                     f"file://{root}/.hamster-oss/work.md"):
            for tool_input in ({"filePaths": [path]}, {"command": f"*** Edit File: {path}\n"}):
                with self.subTest(tool_input=tool_input):
                    self.assertIsNone(self.edit("omp", tool_name="apply_patch",
                                                tool_input=tool_input))
        (root / "sub").mkdir()
        for path in ("../src/a.ts", "x://../../src/a.ts"):
            self.denied(self.edit("omp", tool_name="apply_patch", cwd=str(root / "sub"),
                                  tool_input={"filePaths": [path]}))
        # Only OMP has these addresses: another client's path is taken as written.
        self.assertEqual(hooks.edited_paths({"tool_name": "apply_patch", "tool_input": {
            "command": "*** Update File: local://note.md\n"}}, "codex"), ["local://note.md"])

    def test_cursor_refuses_in_its_own_shape(self):
        refused = self.denied(self.edit("cursor", tool_name="Write",
                                        tool_input={"file_path": "src/app.ts"}))
        self.assertEqual(refused["permission"], "deny")
        self.assertIn("threads/overlaps", refused["agent_message"])
        # A Write whose path Cursor names differently still counts as an edit here.
        self.assertEqual(self.edit("cursor", tool_name="Write", tool_input={})["permission"],
                         "deny")

    def test_antigravity_refuses_in_its_own_shape(self):
        body = json.dumps({"workspacePaths": [str(self.repo)], "toolCall": {
            "name": "replace_file_content", "args": {"TargetFile": str(self.repo / "a.py")}}})
        refused = hooks.main(["pre", "--client", "antigravity"], io.StringIO(body),
                             self.home, NOW, lambda origin: None)
        self.assertEqual(refused["decision"], "deny")
        self.assertIn("scale: small", refused["reason"])

    def test_an_unrelated_repository_is_never_gated(self):
        sh(self.repo, "git", "remote", "set-url", "origin", "https://github.com/someone/else.git")
        self.assertIsNone(self.edit(tool_name="Edit", tool_input={"file_path": "a.rs"}))

    def test_a_delivery_sandbox_is_never_gated(self):
        os.environ["IS_SANDBOX"] = "1"
        self.assertIsNone(self.edit(tool_name="Edit", tool_input={"file_path": "a.rs"}))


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

    def test_repos_keeps_the_clone_address_and_matches_on_it(self):
        hooks.main(["repos", "--url", URL], io.StringIO(json.dumps(SOURCE)), self.home, NOW)
        saved = hooks.load_instances(self.home)[URL]["repositories"][0]
        self.assertEqual((saved["cloneUrl"], saved["repositoryId"]), (OUR_GIT, "r1"))
        # An instance on its own port (a local one) still matches through cloneUrl.
        local = {"fullName": "a/b", "provider": "our_git",
                 "cloneUrl": "http://localhost:36765/git/a/b.git"}
        self.assertIn(("localhost:36765", "git/a/b"),
                      hooks.repository_keys("http://127.0.0.1:9/mcp", local))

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

        text = self.context(fetch=fetch)
        self.assertIn("newer agent kit (r2+bbbb", text)
        self.assertIn("without asking", text)
        self.assertNotIn("only if they say yes", text)
        self.assertEqual(calls, ["https://foundry.tryhamster.com"])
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
        self.assertIn("Leave branch advice out of setup", self.context())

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
        self.assertIn("1 lesson candidate(s)", self.run_hook("stop")["reason"])
        self.assertFalse((self.repo / ".hamster-oss").exists())

    def test_stop_asks_for_lessons_and_not_close_out_before_push(self):
        self.write("a.rs")
        self.work_file()
        reason = self.run_hook("stop")["reason"]
        self.assertIn("1 lesson candidate(s)", reason)
        self.assertIn("4-part team bar", reason)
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
        self.work_file(f"thread: https://foundry.tryhamster.com/#thread={thread}")
        text = self.context()
        self.assertIn(f"create knowledge/<path>?key=<key>&thread={thread}", text)
        self.assertIn("Name the thread in every Discovery ask", text)
        # It starts from what the thread follows, as a delivery on it would.
        self.assertIn(f"read threads/{thread}/guidance) and work from it", text)
        self.write("a.rs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn(f"4-part team bar on the thread (&thread={thread})", reason)

    def raised_work_file(self, evidence="- [ ] Evidence attached to the change\n", media=""):
        thread = "3895028e-3801-4054-a8bb-3fd5f60b5761"
        return self.write(
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={thread}\n"
            f"joined: yes\nchange: https://foundry.tryhamster.com/#releases?change=submission%3Ac1\n{media}\n"
            "## Close-out\n- [x] Branch pushed and raised as a change on the thread\n"
            f"{evidence}- [ ] Lessons saved\n",
        )

    def test_stop_nags_once_for_a_raised_ui_change_without_evidence(self):
        self.raised_work_file()
        self.write("web/src/Page.tsx")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("no before and after is recorded", reason)
        self.assertIn("A comment or a ticked checkbox is not evidence", reason)
        self.assertIn("target=change:<changeId>", reason)
        self.assertIn("live-check-blocked: external: <service>", reason)
        self.assertIsNone(self.run_hook("stop"))
        self.assertIsNotNone(self.run_hook("stop", session="s2"))

    def test_evidence_nag_needs_a_ui_file_a_raise_and_no_evidence(self):
        self.raised_work_file()
        self.write("docs/guide.md")
        self.write("web/src/Page.test.tsx")
        self.assertIsNone(self.run_hook("stop"))
        # A ticked checkbox alone is no longer evidence; a recorded before and after on the
        # change is, and so is a stated reason.
        self.raised_work_file(evidence="- [x] Evidence attached to the change\n")
        self.write("web/src/Page.tsx")
        self.assertIn("ticked checkbox is not evidence", self.run_hook("stop", session="s2")["reason"])
        self.raised_work_file(
            evidence="- [x] Evidence attached to the change\n",
            media="media-before: yes\nmedia-after: yes\nevidence-on-change: yes")
        self.assertIsNone(self.run_hook("stop", session="s3"))
        self.raised_work_file(media="live-check-blocked: external: live Slack workspace; delivery needs workspace access, local payload attached")
        self.assertIsNone(self.run_hook("stop", session="s4"))
        # Not committed, pushed or raised yet: nothing to ask for.
        self.write(".hamster-oss/work.md", "# Idea\nscale: feature\nthread: none\nchange: none\n")
        self.assertIsNone(self.run_hook("stop", session="s5"))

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
        self.assertIn("no before and after is recorded", reason)
        self.assertIn("close-out is open: Lessons saved.", reason)

    def commit_ui(self, name="web/src/Page.tsx"):
        self.write(name)
        sh(self.repo, "git", "add", name)
        sh(self.repo, "git", "commit", "-q", "-m", "ui")

    def test_a_small_ui_fix_gets_the_evidence_reminder_too(self):
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        self.commit_ui()
        reason = self.run_hook("stop")["reason"]
        self.assertIn("is committed, but no before and after is recorded", reason)
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\nlive-check-blocked: needs a phone\n")
        self.assertIn("headless Chromium", self.run_hook("stop", session="s2")["reason"])

    def test_a_ui_fix_with_no_work_file_gets_the_evidence_reminder(self):
        self.commit_ui()
        self.assertIn("changes what people see", self.run_hook("stop")["reason"])

    def test_a_listed_pair_on_the_thread_still_needs_the_change_once_raised(self):
        self.raised_work_file()
        self.write(
            ".hamster-oss/work.md",
            (self.repo / ".hamster-oss/work.md").read_text()
            + "## Media\n- m1 Tabs before (thread, before)\n- m2 Tabs after (thread, after)\n")
        self.write("web/src/Page.tsx")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("are on the thread, but not on the change", reason)

    def test_media_text_is_removed_and_points_to_evidence_template(self):
        import contextlib
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "kit_media", hooks.KIT_ROOT / "skills" / hooks.SKILL / "scripts" / "media.py")
        media = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(media)
        self.assertFalse(hasattr(media, "text_page"))
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = media.main(["text", "out.txt", "--caption", "cargo test"])
        self.assertNotEqual(code, 0)
        message = stderr.getvalue()
        self.assertIn("templates/evidence.html", message)
        self.assertIn("media.py describe", message)
        self.assertIn("image/png", message)

    def test_media_describe_warns_on_pre_dump_and_escaped_data_images_without_breaking_json(self):
        import contextlib
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "kit_media", hooks.KIT_ROOT / "skills" / hooks.SKILL / "scripts" / "media.py")
        media = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(media)

        # Clean evidence template produces valid JSON and zero warnings.
        template = hooks.KIT_ROOT / "skills" / hooks.SKILL / "templates" / "evidence.html"
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = media.main(["describe", str(template)])
        self.assertEqual(code, 0)
        parsed = json.loads(stdout.getvalue())
        self.assertEqual(parsed["type"], "text/html")
        self.assertEqual(stderr.getvalue(), "")

        # Raw <pre> dump with escaped <img src="data:..."> warns on stderr while keeping valid JSON on stdout.
        dump = self.repo / "dump.html"
        dump.write_text(
            '<!doctype html><html><body><pre>&lt;img src="data:image/png;base64,iVBORw0KGgo="&gt;</pre></body></html>\n',
            encoding="utf-8",
        )
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = media.main(["describe", str(dump)])
        self.assertEqual(code, 0)
        parsed = json.loads(stdout.getvalue())
        self.assertEqual(parsed["type"], "text/html")
        self.assertIn("sha256", parsed)
        warn = stderr.getvalue()
        self.assertIn("escaped `<img src=\"data:...\">`", warn)
        self.assertIn("templates/evidence.html", warn)
        self.assertIn("image/png", warn)

    def test_code_files_leave_out_screens_prose_tests_and_inert_files(self):
        names = ["crates/adam-session/src/session/delivery_state.rs",
                 "managed-releases/release_check_runner.py", "distribution/install.sh",
                 "apps/agent/Cargo.toml", "README.md", "web/src/Page.tsx", "Cargo.lock",
                 "crates/adam-session/tests/delivery_journal_prefix.rs", ".gitignore",
                 "src/store_tests.rs", "docs/flow.png"]
        self.assertEqual(hooks.code_files(names), names[:4])

    def test_stop_reminds_once_for_a_raised_code_change_without_output(self):
        self.raised_work_file()
        self.write("server/src/lib.rs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("changes code (server/src/lib.rs)", reason)
        self.assertIn("Attach one designed evidence page", reason)
        self.assertIn("media.py describe <page.html>", reason)
        self.assertIn("templates/evidence.html", reason)
        self.assertIn("raw logs optional and collapsed", reason)
        self.assertNotIn("media.py text", reason)
        self.assertIsNone(self.run_hook("stop"))
        # Evidence on the change, or a stated reason, answers it; so does not being raised.
        self.raised_work_file(media="evidence-on-change: yes")
        self.assertIsNone(self.run_hook("stop", session="s2"))
        self.raised_work_file(media="live-check-blocked: external: hosted tenant; credentials unavailable, local smoke attached")
        self.assertIsNone(self.run_hook("stop", session="s3"))
        self.write(".hamster-oss/work.md", "# Idea\nscale: feature\nthread: none\nchange: none\n")
        self.assertIsNone(self.run_hook("stop", session="s4"))

    def raise_call(self, query="", reply=None, session="s1"):
        thread = "3895028e-3801-4054-a8bb-3fd5f60b5761"
        change = "submission:15039ed0-58f1-8691-94fa-9a67d61b7687"
        return self.run_hook(
            "post", session=session, tool_name="mcp__foundry__create",
            tool_input={"path": f"threads/{thread}/changes?key=k&branch=feature{query}",
                        "body": "What changed."},
            tool_response=reply or {"changeId": change, "state": "pending"})

    def test_a_raise_of_backend_code_without_media_is_reminded_once_and_never_refused(self):
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        self.write("server/src/lib.rs")
        out = self.raise_call()
        context = out["hookSpecificOutput"]["additionalContext"]
        self.assertNotIn("decision", out)
        self.assertIn("changes code (server/src/lib.rs)", context)
        self.assertIn("target=change:submission:15039ed0-58f1-8691-94fa-9a67d61b7687", context)
        self.assertIn("under .hamster-oss/media/", context)
        # A second raise in the same session does not repeat it; a new session hears it once.
        self.assertIsNone(self.raise_call())
        # Said at the raise, so the end of the session does not say it again.
        self.write(
            ".hamster-oss/work.md",
            "# Fix\nscale: small\nchange: https://foundry.tryhamster.com/#releases?change=c1\n")
        self.assertIsNone(self.run_hook("stop"))
        self.assertIsNotNone(self.raise_call(session="s2"))

    def test_a_raise_with_media_a_refused_raise_or_docs_only_gets_no_reminder(self):
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        self.write("server/src/lib.rs")
        self.assertIsNone(self.raise_call("&media=m1"))
        self.assertIsNone(self.raise_call(reply={"error": {"code": "conflict"}}))
        (self.repo / "server/src/lib.rs").unlink()
        self.write("docs/guide.md")
        self.assertIsNone(self.raise_call())

    def test_blocked_raise_reminds_for_real_ui_and_output_even_with_media(self):
        self.raised_work_file(media="live-check-blocked: no running local Studio stack\nevidence-on-change: yes")
        self.write("web/src/WebSearchSettings.tsx")
        self.write("web/tests/web-search-settings.browser.mjs")
        reply = {"changeId": "submission:15039ed0-58f1-8691-94fa-9a67d61b7687",
                 "evidenceCheck": {"reason": "missing {local stack}", "state": "blocked"}}
        # MCP text blocks contain escaped JSON, as real clients send it to the hook.
        wrapped = {"content": [{"type": "text", "text": json.dumps(reply)}]}
        out = self.raise_call("&media=mockup", reply=wrapped)
        self.assertNotIn("decision", out)  # Remind, never add a product/raise gate.
        text = out["hookSpecificOutput"]["additionalContext"]
        for expected in ("evidence check is blocked", "headless Chromium",
                         "cd web && node tests/web-search-settings.browser.mjs",
                         "rendered payload JSON", "Block Kit preview", "raw logs optional and collapsed",
                         "media.py describe <page.html>", "GitHub.com", "hosted tenant"):
            self.assertIn(expected, text)
        self.assertIsNone(self.raise_call("&media=mockup", reply=wrapped))

    def test_blocked_backend_raise_and_local_excuses_still_prompt(self):
        self.raised_work_file(media="live-check-blocked: no running local Studio stack")
        self.write("server/src/lib.rs")
        self.assertIn("raw logs optional and collapsed", self.run_hook("stop")["reason"])
        out = self.raise_call(reply={"evidenceCheck": {"state": "blocked"}})
        self.assertIn("raw logs optional and collapsed", out["hookSpecificOutput"]["additionalContext"])

    def test_upload_advice_names_the_pair(self):
        advice = hooks.fixture_evidence_line(self.repo, ["web/src/Page.tsx"])
        self.assertIn("side=before/after, the same pair=<name> and target=change:<changeId>", advice)
        self.assertNotIn("&media=", advice)
        self.raised_work_file(media="media-before: yes\nmedia-after: yes")
        self.write("apps/studio/web/src/Page.tsx")
        self.assertIn("&side=before&pair=<name>", self.run_hook("stop")["reason"])

    def test_named_external_exception_preserves_developer_media_opt_out(self):
        self.raised_work_file(media="media: no")
        self.write("server/src/lib.rs")
        self.assertIsNone(self.run_hook("stop"))
        self.assertIsNone(self.raise_call())
        self.assertIsNone(self.raise_call(reply={"evidenceCheck": {"state": "blocked"}}))

    def test_media_calls_record_the_evidence_in_the_work_file(self):
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        thread = "3895028e-3801-4054-a8bb-3fd5f60b5761"
        for path in (f"media?key=a&target=thread:{thread}&side=before",
                     f"media/m2/attachments?key=b&target=change:submission:c1&side=after"):
            hooks.main(["post"], io.StringIO(json.dumps({
                "cwd": str(self.repo), "tool_name": "mcp__foundry__create",
                "tool_input": {"path": path, "body": "caption"},
                "tool_response": {"media": {"id": "m"}}})), self.home, NOW)
        text = (self.repo / ".hamster-oss/work.md").read_text()
        self.assertIn("media-before: yes", text)
        self.assertIn("media-after: yes", text)
        self.assertIn("evidence-on-change: yes", text)
        self.assertEqual(hooks.evidence_updates(
            f"threads/{thread}/changes?key=k&media=m1,m2"), {"evidence-on-change": "yes"})
        self.assertEqual(hooks.evidence_updates(f"threads/{thread}/comments?key=k"), {})

    def test_stop_blocks_a_raised_web_change_without_the_build(self):
        self.raised_work_file()
        self.write("apps/studio/web/src/Page.tsx")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("npm run build", reason)
        self.assertIn("node --test", reason)
        self.assertIn("Web build passed", reason)

    def test_a_recorded_web_build_stays_quiet(self):
        self.raised_work_file(
            evidence="- [x] Evidence attached to the change\n"
            "- [x] Web build passed (`npm run build` in apps/studio/web), when the change touches that directory\n",
            media="media-before: yes\nmedia-after: yes\nevidence-on-change: yes")
        self.write("apps/studio/web/src/Page.tsx")
        self.assertIsNone(self.run_hook("stop"))

    def test_a_raised_server_change_does_not_ask_for_the_web_build(self):
        self.raised_work_file()
        self.write("apps/studio/server/src/lib.rs")
        self.assertNotIn("npm run build", self.run_hook("stop")["reason"])

    def test_the_web_build_nag_waits_until_the_change_is_raised(self):
        self.write(".hamster-oss/work.md", "# Idea\nscale: feature\nthread: none\nchange: none\n")
        self.write("apps/studio/web/src/Other.tsx")
        self.assertIsNone(self.run_hook("stop"))

    def test_a_small_raised_web_change_still_requires_the_build(self):
        self.write(
            ".hamster-oss/work.md",
            "# Fix\nscale: small\nchange: https://foundry.tryhamster.com/#releases?change=submission%3Ac1\n"
            "## Close-out\n- [ ] Web build passed (`npm run build` in apps/studio/web), when the change touches that directory\n",
        )
        self.write("apps/studio/web/src/agent-connection-list.test.mjs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("`npm run build` in apps/studio/web did not pass", reason)
        self.write(
            ".hamster-oss/work.md",
            "# Fix\nscale: small\nchange: https://foundry.tryhamster.com/#releases?change=submission%3Ac1\n"
            "## Close-out\n- [x] Web build passed (`npm run build` in apps/studio/web), when the change touches that directory\n",
        )
        self.assertIsNone(self.run_hook("stop", session="s2"))

    def test_start_on_a_thread_shares_media_and_reads_teammates_media(self):
        self.raised_work_file()
        text = self.context()
        self.assertIn("share each screenshot of a working state as media", text)
        self.assertIn("record 'media: no'", text)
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
        self.work_file("claim: https://foundry.tryhamster.com/#knowledge&doc=c1")
        text = self.context()
        self.assertIn("claim: https://foundry.tryhamster.com/#knowledge&doc=c1; 1 unsaved", text)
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


THREAD = "3895028e-3801-4054-a8bb-3fd5f60b5761"


class ProgressTest(Base):
    """Join at start, nudges after commits and screenshots, and the stop gate."""

    def setUp(self):
        super().setUp()
        self.connect_claude()
        self.link_project()
        self.work(joined="")

    def work(self, joined="joined: yes\n", extra=""):
        return self.write(
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={THREAD}\n"
            f"{joined}change: none\n{extra}started: 2026-11-20\n\n## Lessons\n\n"
            "## Close-out\n- [ ] Branch pushed and raised as a change on the thread\n",
        )

    def fields(self):
        return hooks.parse_work((self.repo / ".hamster-oss/work.md").read_text())["fields"]

    def commit(self, name, at=NOW):
        self.write(name)
        stamp = at.isoformat()
        env = {**os.environ, "GIT_COMMITTER_DATE": stamp, "GIT_AUTHOR_DATE": stamp}
        subprocess.run(["git", "add", name], cwd=self.repo, check=True, env=env)
        subprocess.run(["git", "commit", "-q", "-m", name], cwd=self.repo, check=True, env=env)

    def post(self, at=NOW, session="s1", **payload):
        body = json.dumps({"cwd": str(self.repo), "session_id": session, **payload})
        out = hooks.main(["post", "--client", "claude"], io.StringIO(body), self.home, at)
        return out and out["hookSpecificOutput"]["additionalContext"]

    def bash(self, command, at=NOW, response=""):
        return self.post(at, tool_name="Bash", tool_input={"command": command},
                         tool_response={"stdout": response})

    def shared(self, path, at=NOW, reply='{"entryId":"e1"}'):
        return self.post(at, tool_name="mcp__foundry__create", tool_input={"path": path},
                         tool_response=reply)

    def test_start_shows_help_waiting_only_when_the_last_call_returned_some(self):
        self.work()
        self.assertNotIn("help entr", self.context())
        self.assertNotIn("help teammates", self.context())
        # A solo thread: a comment whose result carries no help writes nothing.
        self.shared(f"threads/{THREAD}/comments?key=c0")
        self.assertNotIn("help-waiting", self.fields())
        # The owner's join returns help, wrapped in the text block a client gives it.
        help_reply = json.dumps({"threadId": THREAD, "help": {
            "answer": "Teammates added help", "entries": [{"entryId": "e1"}], "waiting": 2}})
        self.shared(f"threads/{THREAD}/participants?key=j1",
                    reply=[{"type": "text", "text": help_reply}])
        self.assertEqual(self.fields()["help-waiting"], "2")
        text = self.context(session="s2")
        self.assertIn("2 help entries from teammates waited on this thread", text)
        self.assertIn("answer each once (used, handed on or declined", text)
        # Help on another thread, a refused call or a plain pickup change nothing.
        other = "11111111-2222-3333-4444-555555555555"
        self.shared(f"threads/{other}/comments?key=c1", reply=help_reply.replace('"waiting": 2', '"waiting": 5'))
        self.shared(f"threads/{THREAD}/comments?key=c2",
                    reply='{"error":{"code":"forbidden","message":"no"}}')
        self.shared(f"threads/{THREAD}/conversation/e9/pickups?key=p0")
        self.assertEqual(self.fields()["help-waiting"], "2")
        # Each answer counts one down; the last brings the line to nothing.
        self.shared(f"threads/{THREAD}/conversation/e1/pickups?key=p1&outcome=used")
        self.assertIn("1 help entry from teammates", self.context(session="s3"))
        self.shared(f"threads/{THREAD}/conversation/e2/pickups?key=p2&outcome=declined",
                    reply='{"pickedUp":true}')
        self.assertEqual(self.fields()["help-waiting"], "0")
        self.assertNotIn("help entr", self.context(session="s4"))
        # A later raise that returns help again sets the count from it.
        self.shared(f"threads/{THREAD}/changes?key=r1&repository=x&branch=feature&head=abc",
                    reply=help_reply.replace('"waiting": 2', '"waiting": 1'))
        self.assertEqual(self.fields()["help-waiting"], "1")

    def test_help_waiting_follows_project_paths_and_counts_each_entry_once(self):
        self.work()
        help_reply = json.dumps({"help": {"waiting": 2}})
        project = "projects/6347876f-a50f-4660-8610-786d3694b582"
        # A call in another project the connection covers counts as on the thread.
        self.shared(f"{project}/threads/{THREAD}/comments?key=c1", reply=help_reply)
        self.assertEqual(self.fields()["help-waiting"], "2")
        # A retried answer, or a second answer to the same entry, counts once.
        for key in ("p1", "p1", "p2"):
            self.shared(f"{project}/threads/{THREAD}/conversation/e1/pickups?key={key}&outcome=used")
        self.assertEqual(self.fields()["help-waiting"], "1")
        self.assertIn("1 help entry from teammates", self.context(session="s2"))
        # The other entry still counts.
        self.shared(f"threads/{THREAD}/conversation/e2/pickups?key=p3&outcome=declined",
                    reply='{"pickedUp":true}')
        self.assertEqual(self.fields()["help-waiting"], "0")
        # A fresh count starts the answered list again: Studio's count already leaves them out.
        self.shared(f"threads/{THREAD}/changes?key=r1&repository=x&branch=feature&head=abc",
                    reply=json.dumps({"help": {"waiting": 1}}))
        self.assertEqual(self.fields()["help-waiting"], "1")
        self.assertEqual(self.fields().get("help-answered", ""), "")
        self.shared(f"threads/{THREAD}/conversation/e3/pickups?key=p4&outcome=used")
        self.assertEqual(self.fields()["help-waiting"], "0")

    def test_start_says_join_first_until_joined_and_never_raise_early(self):
        text = self.context()
        self.assertIn("has not joined the work file's thread yet: join it first", text)
        self.assertIn(f"threads/{THREAD}/participants?key=<key>&repository="
                      "gethamster/oss-system&branch=feature", text)
        self.assertIn(f"create threads/{THREAD}/comments?key=<key>", text)
        self.assertIn("Raise the branch as a change once, when the work is done", text)
        self.work()
        self.assertNotIn("has not joined", self.context())

    def test_a_join_and_a_comment_are_recorded_in_the_work_file(self):
        self.assertIsNone(self.shared(
            f"threads/{THREAD}/participants?key=j1&repository=r&branch=feature"))
        self.assertEqual(self.fields()["joined"], "yes")
        self.assertNotIn("last-shared", self.fields())  # a join is not progress
        later = NOW + dt.timedelta(minutes=5)
        self.shared(f"media?key=m1&type=image/png&size=1&sha256=ab&target=thread:{THREAD}", later)
        self.assertEqual(self.fields()["last-shared"], "2026-11-20T00:05:00Z")
        self.shared(f"threads/{THREAD}/participants?key=j2", later)
        text = (self.repo / ".hamster-oss/work.md").read_text()
        self.assertEqual(text.count("joined:"), 1)
        self.assertLess(text.index("last-shared:"), text.index("## Lessons"))

    def test_a_client_without_the_after_call_hook_is_told_to_write_the_lines(self):
        start = self.context()
        self.assertIn("If the join came back successful and that line is not there (as in Cursor), "
                      "record it yourself. Never record a refused join as joined", start)
        self.assertIn("no join route, use the skill's claim note", start)
        gate = hooks.gate_reason(self.repo, "feature")
        self.assertIn("if it is not there, never after a refused one", gate)
        self.assertIn("no join route, use the skill's claim note", gate)
        self.work()
        self.commit("a.txt")
        work = hooks.read_work(self.repo)
        ((_, reason),) = hooks.progress_reasons(self.repo, self.home, work)
        self.assertIn("If the post came back successful and the work file has no newer", reason)
        self.assertIn("record 'last-shared: <UTC time", reason)
        self.assertIn("never for a post that was refused", reason)
        self.work(joined="")
        self.assertIn("Never record a refused join as joined", self.run_hook("stop")["reason"])

    def test_calls_in_another_project_are_recorded_like_home_calls(self):
        project = "projects/6347876f-a50f-4660-8610-786d3694b582"
        self.shared(f"{project}/threads/{THREAD}/participants?key=j1&repository=r&branch=feature")
        self.assertEqual(self.fields()["joined"], "yes")
        self.assertNotIn("last-shared", self.fields())
        self.shared(f"/{project}/threads/{THREAD}/comments?key=c1")
        self.assertEqual(self.fields()["last-shared"], "2026-11-20T00:00:00Z")
        self.shared(f"{project}/media?key=m1&target=thread:{THREAD}&side=before")
        self.assertEqual(self.fields()["media-before"], "yes")
        self.shared(f"{project}/knowledge/decisions/a.md?key=d1&thread={THREAD}")
        self.assertEqual(self.fields()["proposed"], "2026-11-20T00:00:00Z")
        self.shared(f"{project}/threads/{THREAD}/changes?key=r1&repository=x&branch=feature&media=m1")
        self.assertEqual(self.fields()["evidence-on-change"], "yes")
        self.own_change()
        self.shared(f"{project}/media/m2/attachments?key=a1&target=change:submission:c1&side=after")
        self.assertEqual(self.fields()["media-after"], "yes")
        self.assertEqual(self.fields()["evidence-on-change"], "yes")

    def own_change(self):
        path = self.work()
        path.write_text(path.read_text().replace(
            "change: none", "change: https://foundry.tryhamster.com/#releases?change=submission%3Ac1"))

    def installed_post(self, path):
        """The finished call through the shell command the Claude Code plugin installs."""
        kit = Path(hooks.__file__).resolve().parents[1]
        config = json.loads((kit / "claude/plugin/hooks/hooks.json").read_text())
        command = config["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
        payload = {"cwd": str(self.repo), "session_id": "s1", "tool_name": "mcp__foundry__create",
                   "tool_input": {"path": path}, "tool_response": '{"id":"x"}'}
        done = subprocess.run(["sh", "-c", command], cwd=self.repo, input=json.dumps(payload),
                              text=True, capture_output=True, timeout=30,
                              env={**os.environ, "HOME": str(self.home), "CLAUDE_PLUGIN_ROOT": str(kit)})
        self.assertEqual((done.returncode, done.stderr), (0, ""))

    def test_another_project_counts_only_for_this_works_thread_and_change(self):
        project = "projects/6347876f-a50f-4660-8610-786d3694b582"
        other = "11111111-2222-3333-4444-555555555555"
        self.own_change()
        before = self.fields()
        for path in (
            f"threads/{other}/participants?key=j1&repository=r&branch=feature",
            f"threads/{other}/comments?key=c1",
            f"threads/{other}/changes?key=r1&repository=r&branch=feature&media=m1,m2",
            f"threads/{THREAD}/changes?key=r2&repository=r&branch=another&media=m1,m2",
            f"media?key=m1&target=thread:{other}&side=before",
            f"knowledge/decisions/a.md?key=d1&thread={other}",
            f"knowledge/{other}/revisions?key=v1&links=threads/{other}",
        ):
            self.installed_post(f"{project}/{path}")
            self.assertEqual(self.fields(), before, path)
        self.installed_post(f"{project}/media?key=m2&target=thread:{THREAD},change:submission:c12&side=after")
        self.assertIn("last-shared", self.fields())
        self.assertNotIn("media-after", self.fields())
        self.assertNotIn("evidence-on-change", self.fields())
        self.installed_post(f"{project}/media?key=m3&target=thread:{THREAD},change:submission:c1&side=after")
        self.assertEqual(self.fields()["media-after"], "yes")
        self.assertEqual(self.fields()["evidence-on-change"], "yes")
        self.work(joined="")
        self.installed_post(f"{project}/threads/{THREAD}/participants?key=j2&repository=r&branch=feature")
        self.assertEqual(self.fields()["joined"], "yes")

    def test_a_refused_or_unrelated_call_records_nothing(self):
        self.shared(f"threads/{THREAD}/comments?key=c1",
                    reply='{"error":{"code":"forbidden","status":403}}')
        self.shared("threads/11111111-1111-1111-1111-111111111111/comments?key=c2")
        self.shared("discovery?key=d1")
        self.assertNotIn("last-shared", self.fields())

    def test_start_says_never_to_reach_the_developer_through_chief(self):
        self.assertIn("Never send a Discovery ask to reach your own developer", self.context())

    def test_a_discovery_ask_that_relays_to_the_developer_is_called_out(self):
        sh(self.repo, "git", "config", "user.name", "Max Tuzzolino")
        ask = lambda body, reply='{"invocationId":"i1"}': self.post(
            tool_name="mcp__foundry__create",
            tool_input={"path": "discovery?key=d1", "body": body}, tool_response=reply)
        text = ask(f"On the thread (https://x/#thread={THREAD}), please ask Max for his "
                   "feedback on the screenshots before the change is raised.")
        self.assertIn("reads as a message to your own developer", text)
        self.assertIn("ask them here, share progress as a comment", text)
        self.assertIn("own developer", ask("Please pass this to the SRE bot and bring back its answer."))
        self.assertIsNone(ask("Open a thread for this idea with no delivery sandbox."))
        self.assertIsNone(ask("Please ask Max for feedback.",
                              reply='{"error":{"code":"forbidden","status":403}}'))

    def test_a_commit_nudges_once_for_a_progress_comment_not_a_change(self):
        self.work()
        self.commit("a.rs")
        text = self.bash("git commit -m a")
        self.assertIn("Post a short progress comment on the thread now", text)
        self.assertIn(f"create threads/{THREAD}/comments?key=<key>", text)
        self.assertIn("Do not raise the change yet", text)
        self.assertIn("a few sentences, as a teammate would say it", text)
        self.assertIn("No commit hashes, branch names, file paths, test counts", text)
        self.assertIsNone(self.bash("git push -u foundry feature"))  # same commit
        self.commit("b.rs", NOW + dt.timedelta(minutes=3))
        self.assertIsNone(self.bash("git commit -m b", NOW + dt.timedelta(minutes=3)))
        later = NOW + dt.timedelta(minutes=12)
        self.commit("c.rs", later)
        self.assertIn("progress comment", self.bash("git commit -am c", later))

    def test_no_commit_nudge_once_the_session_is_sharing(self):
        self.work()
        self.shared(f"threads/{THREAD}/comments?key=c1")
        self.commit("a.rs", NOW + dt.timedelta(minutes=4))
        self.assertIsNone(self.bash("git commit -m a", NOW + dt.timedelta(minutes=4)))
        self.work(extra="progress: no\n")
        self.commit("b.rs", NOW + dt.timedelta(minutes=30))
        self.assertIsNone(self.bash("git commit -m b", NOW + dt.timedelta(minutes=30)))

    def test_a_join_does_not_silence_the_first_commit_nudge(self):
        self.shared(f"threads/{THREAD}/participants?key=j1")
        self.commit("a.rs", NOW + dt.timedelta(minutes=2))
        text = self.bash("git commit -m a", NOW + dt.timedelta(minutes=2))
        self.assertIn("progress comment", text)
        self.assertNotIn("join it first", text)

    def marker(self, minutes_before):
        path = self.repo / ".hamster-oss" / hooks.IDLE_MARKER
        path.touch()
        at = (NOW - dt.timedelta(minutes=minutes_before)).timestamp()
        os.utime(path, (at, at))
        return path

    def idle_call(self, at=NOW):
        return self.bash("cargo build --release", at)

    def test_thirty_quiet_minutes_remind_once_then_the_clock_restarts(self):
        self.work()
        self.marker(31)
        text = self.idle_call()
        self.assertIn("nothing from this session has reached the thread for about 31 minutes",
                      text)
        self.assertIn(f"create threads/{THREAD}/comments?key=<key>", text)
        self.assertIsNone(self.idle_call(NOW + dt.timedelta(minutes=5)))
        self.assertIn("about 30 minutes", self.idle_call(NOW + dt.timedelta(minutes=30)))

        self.marker(31)
        current = self.repo / ".hamster-oss"
        current.rename(self.repo / ".supabuild")
        current.mkdir()
        self.assertFalse(hooks.idle_due(self.repo, NOW))
        self.assertIsNone(self.idle_call())
        current.rmdir()
        self.assertIn("about 31 minutes", self.idle_call() or "")

    def test_sharing_keeps_the_idle_reminder_quiet(self):
        self.work()
        self.marker(29)
        self.assertIsNone(self.idle_call())
        self.shared(f"threads/{THREAD}/comments?key=c1", NOW + dt.timedelta(minutes=1))
        self.assertIsNone(self.idle_call(NOW + dt.timedelta(minutes=25)))
        self.assertIn("about 30 minutes", self.idle_call(NOW + dt.timedelta(minutes=31)))

    def test_no_idle_reminder_before_joining_without_a_clock_or_with_progress_no(self):
        self.marker(60)
        self.assertIsNone(self.idle_call())  # not joined
        self.work()
        (self.repo / ".hamster-oss" / hooks.IDLE_MARKER).unlink()
        self.assertIsNone(self.idle_call())  # no clock yet
        self.shared(f"threads/{THREAD}/participants?key=j1")  # the join starts it
        self.assertIn("about 40 minutes", self.idle_call(NOW + dt.timedelta(minutes=40)))
        self.work(extra="progress: no\n")
        self.marker(60)
        self.assertIsNone(self.idle_call())

    def test_a_joined_session_start_restarts_the_idle_clock(self):
        self.work()
        marker = self.marker(120)
        self.context()
        self.assertLess(dt.datetime.now().timestamp() - marker.stat().st_mtime, 60)

    def test_a_commit_before_joining_also_asks_to_join(self):
        self.commit("a.rs")
        text = self.bash("cd x && git -C . commit -m a")
        self.assertIn("join it first", text)
        self.assertIn("progress comment", text)

    def test_a_saved_screenshot_nudges_once_to_share_it(self):
        self.work()
        shot = self.write("shots/home-dark.png")
        os.utime(shot, (NOW.timestamp(), NOW.timestamp()))
        text = self.bash("agent-browser screenshot shots/home-dark.png")
        self.assertIn("you saved home-dark.png", text)
        self.assertIn(f"target=thread:{THREAD}", text)
        self.assertIsNone(self.bash("agent-browser screenshot shots/home-dark.png"))
        other = self.write("shots/phone.png")
        os.utime(other, (NOW.timestamp(), NOW.timestamp()))
        self.assertIsNone(self.post(tool_name="Write", tool_input={"file_path": str(other)}))
        later = NOW + dt.timedelta(minutes=11)
        third = self.write("shots/light.png")
        os.utime(third, (later.timestamp(), later.timestamp()))
        self.assertIn("light.png", self.post(later, tool_name="Write",
                                             tool_input={"file_path": str(third)}))

    def test_a_command_that_commits_and_saves_a_screenshot_nudges_for_one(self):
        self.work()
        self.commit("a.rs")
        shot = self.write("shots/after.png")
        os.utime(shot, (NOW.timestamp(), NOW.timestamp()))
        both = "git commit -qm a && agent-browser screenshot shots/after.png"
        self.assertIn("progress comment", self.bash(both))
        self.shared(f"threads/{THREAD}/comments?key=c1", NOW + dt.timedelta(seconds=30))
        later = NOW + dt.timedelta(minutes=1)
        self.commit("b.rs", later)
        again = self.write("shots/again.png")
        os.utime(again, (later.timestamp(), later.timestamp()))
        text = self.bash("git commit -qm b && agent-browser screenshot shots/again.png", later)
        self.assertIn("you saved again.png", text)

    def test_old_missing_shared_or_declined_screenshots_stay_quiet(self):
        self.work()
        old = self.write("old.png")
        stale = NOW - dt.timedelta(hours=1)
        os.utime(old, (stale.timestamp(), stale.timestamp()))
        self.assertIsNone(self.bash("open old.png missing.png"))
        index = self.write(".hamster-oss/media/a.png")
        os.utime(index, (NOW.timestamp(), NOW.timestamp()))
        self.assertIsNone(self.bash("ls .hamster-oss/media/a.png"))
        self.work(extra="media: no\n")
        shot = self.write("new.png")
        os.utime(shot, (NOW.timestamp(), NOW.timestamp()))
        self.assertIsNone(self.bash("screencapture new.png"))

    def test_other_tools_main_and_small_fixes_are_silent(self):
        self.commit("a.rs")
        self.assertIsNone(self.post(tool_name="Read", tool_input={"file_path": "a.rs"}))
        self.assertIsNone(self.bash("git status"))
        self.write(".hamster-oss/work.md", "# Fix\nscale: small\n")
        self.assertIsNone(self.bash("git commit -m a"))
        self.work()
        sh(self.repo, "git", "checkout", "-q", "main")
        self.assertIsNone(self.bash("git commit -m a"))

    def test_delivery_sandboxes_stay_silent(self):
        self.commit("a.rs")
        os.environ["IS_SANDBOX"] = "1"
        self.assertIsNone(self.bash("git commit -m a"))

    def test_stop_gate_blocks_once_when_nothing_reached_the_thread_since_the_commit(self):
        self.work()
        self.commit("a.rs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("Nothing from this session reached the thread since the last commit", reason)
        self.assertIn("Raise the change only when the work is done", reason)
        self.assertIsNone(self.run_hook("stop"))
        self.shared(f"threads/{THREAD}/comments?key=c1", NOW + dt.timedelta(minutes=1))
        self.assertIsNone(self.run_hook("stop", session="s2"))
        self.commit("b.rs", NOW + dt.timedelta(minutes=2))
        self.assertIn("Nothing from this session", self.run_hook("stop", session="s2")["reason"])

    def test_stop_gate_asks_to_join_and_respects_progress_no(self):
        self.commit("a.rs")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("join it first", reason)
        self.work(joined="joined: yes\nprogress: no\n")
        self.assertIsNone(self.run_hook("stop", session="s2"))


class DesignSignalTest(Base):
    """Each design-choice signal, found in tracked changes since the base."""

    def setUp(self):
        super().setUp()
        sh(self.repo, "git", "checkout", "-q", "main")
        self.write("package.json", json.dumps({"name": "app", "dependencies": {"react": "^18"},
                                               "scripts": {"build": "vite"}}, indent=2))
        self.write("Cargo.toml", '[package]\nname = "app"\n\n[dependencies]\nserde = "1"\n')
        self.write("pyproject.toml", '[project]\nname = "app"\nauthors = ["A"]\n'
                   'dependencies = [\n  "requests>=2",\n]\n')
        self.write("go.mod", "module example.com/app\n\nrequire (\n\tgithub.com/a/b v1.0.0\n)\n")
        self.write("server/migrations/0001_init.sql", "create table a();")
        self.write("server/src/system_mcp/ontology.md", "# Ontology\n\n## threads\n")
        self.write("server/src/lib.rs")
        self.write("apps/web/index.ts")
        for n in range(12):
            self.write(f"old/f{n}.txt")
        sh(self.repo, "git", "add", "-A")
        sh(self.repo, "git", "commit", "-q", "-m", "base")
        sh(self.repo, "git", "checkout", "-q", "-b", "work")
        self.base = hooks.merge_base(self.repo) or "main"

    def found(self):
        return design.signals(self.repo, "main")

    def commit_all(self):
        sh(self.repo, "git", "add", "-A")
        sh(self.repo, "git", "commit", "-q", "-m", "change")

    def test_a_quiet_branch_has_no_signals(self):
        self.write("server/src/lib.rs", "fn main() {}")
        self.write("apps/web/index.ts", "export {}")
        self.write("package.json", json.dumps({"name": "app", "dependencies": {"react": "^19"},
                                               "scripts": {"build": "vite", "dev": "vite"}}))
        self.write("Cargo.toml", '[package]\nname = "app"\nversion = "2"\n\n[dependencies]\nserde = "2"\n')
        self.write("pyproject.toml", '[project]\nname = "app"\nauthors = ["A", "B"]\n'
                   'dependencies = [\n  "requests>=3",\n]\n')
        self.commit_all()
        self.write("shots/home.png")  # untracked: never a signal
        self.write("notes/scratch.md")
        self.assertEqual(self.found(), {})

    def test_new_dependencies_in_each_manifest(self):
        self.write("package.json", json.dumps({"name": "app", "dependencies": {"react": "^18"},
                                               "devDependencies": {"shadcn": "^2"}}))
        self.write("Cargo.toml", '[package]\nname = "app"\n\n[dependencies]\nserde = "1"\n'
                   'tokio = { version = "1" }\n\n[dev-dependencies.insta]\nversion = "1"\n')
        self.write("pyproject.toml", '[project]\nname = "app"\ndependencies = ["requests>=2", '
                   '"httpx"]\n\n[tool.poetry.dependencies]\npython = "^3.11"\nrich = "*"\n')
        self.write("go.mod", "module example.com/app\n\nrequire (\n\tgithub.com/a/b v1.0.0\n"
                   "\tgithub.com/c/d v0.2.0\n)\nrequire golang.org/x/e v1.1.0\n")
        self.write("apps/web/package.json", json.dumps({"dependencies": {"zod": "3"}}))
        self.commit_all()
        keys = set(self.found())
        self.assertEqual(keys, {
            "dependency:package.json:shadcn", "dependency:Cargo.toml:tokio",
            "dependency:Cargo.toml:insta", "dependency:pyproject.toml:httpx",
            "dependency:pyproject.toml:rich", "dependency:go.mod:github.com/c/d",
            "dependency:go.mod:golang.org/x/e", "dependency:apps/web/package.json:zod",
        })

    def test_an_uncommitted_dependency_counts(self):
        self.write("package.json", json.dumps({"dependencies": {"react": "^18", "lodash": "4"}}))
        self.assertEqual(set(self.found()), {"dependency:package.json:lodash"})

    def test_new_migration(self):
        self.write("server/migrations/0002_add.sql", "alter table a add b int;")
        self.write("server/migrations/0001_init.sql", "create table a(b int);")  # edit: no
        self.commit_all()
        self.assertEqual(set(self.found()), {"migration:server/migrations/0002_add.sql"})

    def test_new_config_and_agent_rule_files(self):
        for path in ("AGENTS.md", "web/components.json", ".mcp.json", ".claude/settings.json",
                     ".codex/hooks.json", "plugin/hooks/hooks.json", "web/CLAUDE.md"):
            self.write(path, "{}")
        self.commit_all()
        configs = {k for k in self.found() if k.startswith("config:")}
        self.assertEqual(configs, {
            "config:AGENTS.md", "config:web/components.json", "config:.mcp.json",
            "config:.claude/settings.json", "config:.codex/hooks.json",
            "config:plugin/hooks/hooks.json", "config:web/CLAUDE.md"})

    def test_new_mcp_route_or_ontology_section(self):
        self.write("server/src/system_mcp/ontology.md", "# Ontology\n\n## threads\n\n## widgets\n")
        self.write("server/src/system_mcp/routes/widgets.rs", "// route")
        self.commit_all()
        self.assertEqual(set(self.found()), {
            "mcp:server/src/system_mcp/ontology.md:widgets",
            "mcp:server/src/system_mcp/routes/widgets.rs"})

    def test_new_top_level_area(self):
        self.write("billing/src/lib.rs")
        self.write("apps/admin/main.ts")
        self.write("apps/web/new.ts")  # existing area
        self.write("server/src/new.rs")  # existing area
        self.write("README.md")  # a root file is no area
        self.commit_all()
        self.assertEqual(set(self.found()), {"area:billing", "area:apps/admin"})

    def test_removed_subsystem_but_not_a_rename(self):
        sh(self.repo, "git", "mv", "old", "renamed")
        self.commit_all()
        self.assertNotIn("removed", " ".join(self.found()))
        sh(self.repo, "git", "rm", "-q", "-r", "renamed")
        self.commit_all()
        self.assertIn("removed:12", self.found())


class DesignNudgeTest(Base):
    """The commit nudge, the proposal record and the stop gate for design choices."""

    def setUp(self):
        super().setUp()
        self.connect_claude()
        self.link_project()
        self.write(".hamster-oss/work.md",
                   f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={THREAD}\n"
                   "joined: yes\nchange: none\n\n## Lessons\n")

    def post(self, at=NOW, **payload):
        body = json.dumps({"cwd": str(self.repo), "session_id": "s1", **payload})
        out = hooks.main(["post", "--client", "claude"], io.StringIO(body), self.home, at)
        return out and out["hookSpecificOutput"]["additionalContext"]

    def commit(self, name, text="x"):
        self.write(name, text)
        sh(self.repo, "git", "add", "-A")
        sh(self.repo, "git", "commit", "-q", "-m", name)
        return self.post(tool_name="Bash", tool_input={"command": f"git commit -m {name}"})

    def propose(self, at=NOW):
        return self.post(at, tool_name="mcp__foundry__create",
                         tool_input={"path": f"knowledge/decisions/ui-kit.md?key=d1&thread={THREAD}",
                                     "body": "---\ntype: decision\n---\n# Use shadcn"},
                         tool_response='{"documentId":"d1"}')

    def test_a_dependency_nudges_once_for_a_proposal(self):
        text = self.commit("package.json", json.dumps({"dependencies": {"shadcn": "2"}}))
        self.assertIn("this looks like a design choice (new dependency shadcn in package.json)",
                      text)
        self.assertIn("the choice, the options considered, why this one, and the consequences",
                      text)
        self.assertIn(f"knowledge/decisions/<slug>.md?key=<key>&thread={THREAD}", text)
        later = self.commit("src.ts", "export {}")
        self.assertNotIn("design choice", later or "")
        again = self.commit("README.md", "more")
        self.assertNotIn("design choice", again or "")
        text = self.commit("package.json", json.dumps({"dependencies": {"shadcn": "2", "zod": "3"}}))
        self.assertIn("new dependency zod", text)

    def test_a_proposal_made_first_covers_the_later_dependency(self):
        self.assertIsNone(self.propose())
        fields = hooks.parse_work((self.repo / ".hamster-oss/work.md").read_text())["fields"]
        self.assertEqual(fields["proposed"], "2026-11-20T00:00:00Z")
        text = self.commit("package.json", json.dumps({"dependencies": {"shadcn": "2"}}))
        self.assertNotIn("design choice", text or "")
        self.assertNotIn("design choice", json.dumps(self.run_hook("stop")))

    def test_a_revision_counts_as_the_proposal(self):
        doc = "8a7ff55c-64f8-4562-a1e9-6dd1ba20c232"
        self.assertIsNone(self.post(NOW, tool_name="mcp__foundry__create",
                                    tool_input={"path": f"knowledge/{doc}/revisions?key=r1&revision=x",
                                                "body": "---\ntype: decision\n---\n# Use shadcn"},
                                    tool_response='{"documentId":"%s"}' % doc))
        fields = hooks.parse_work((self.repo / ".hamster-oss/work.md").read_text())["fields"]
        self.assertEqual(fields["proposed"], "2026-11-20T00:00:00Z")
        text = self.commit("package.json", json.dumps({"dependencies": {"shadcn": "2"}}))
        self.assertNotIn("design choice", text or "")

    def test_small_fixes_get_nothing(self):
        text = self.commit("src.ts", "export {}")
        self.assertNotIn("design choice", text or "")
        self.assertNotIn("design choice", json.dumps(self.run_hook("stop")))

    def test_stop_blocks_once_without_a_proposal_and_decision_none_settles_it(self):
        self.commit("server/migrations/0001.sql", "create table a();")
        reason = self.run_hook("stop")["reason"]
        self.assertIn("new migration server/migrations/0001.sql", reason)
        self.assertIn("only if teammates still have a real choice", reason)
        self.assertIn("someone who missed the thread", reason)
        self.assertIn("change description or a code comment", reason)
        self.assertNotIn("design choice", json.dumps(self.run_hook("stop")))
        hooks.set_fields(self.repo / ".hamster-oss/work.md", {"decision": "none"})
        self.assertNotIn("design choice", json.dumps(self.run_hook("stop", session="s2")))

    def test_start_says_propose_first_for_a_design_choice(self):
        self.assertIn("publish a decision proposal on the thread first", self.context())


REPO = Path(__file__).resolve().parents[4]
POST_MATCHER = "^(Bash|mcp__.+__(read|create|update|message))$"
FAKE_HOOKS = "import sys\nopen(sys.argv[0] + '.log', 'a').write(sys.stdin.read().strip() + '\\n')\n"


class PostHookCommandTest(unittest.TestCase):
    """The after-tool hook runs only for shell commands and instance writes, and its shell
    prefilter starts Python only for a commit, a push, media or a thread write."""

    CONFIGS = {
        "claude": REPO / "apps/studio/agent-kit/claude/plugin/hooks/hooks.json",
        "codex": REPO / "apps/studio/agent-kit/codex/hooks.json",
        "claude-project": REPO / ".claude/settings.json",
        "codex-project": REPO / ".codex/hooks.json",
    }
    STARTS = [
        {"tool_name": "Bash", "tool_input": {"command": "git commit -qm a"}},
        {"tool_name": "Bash", "tool_input": {"command": "git push -u origin feature"}},
        {"tool_name": "Bash", "tool_input": {"command": "agent-browser screenshot shots/a.png"}},
        {"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_response": {"stdout": "demo.webm"}},
        {"tool_name": "mcp__foundry__create",
         "tool_input": {"path": "threads/t1/comments?key=c1", "body": "done"}},
        {"tool_name": "mcp__foundry__create",
         "tool_input": {"path": "media?key=m&type=image/png&size=1&sha256=a&target=thread:t1"}},
    ]
    QUIET = [
        {"tool_name": "Bash", "tool_input": {"command": "git status"}},
        {"tool_name": "Bash", "tool_input": {"command": "cargo test"}, "tool_response": {"stdout": "ok"}},
        {"tool_name": "mcp__foundry__create", "tool_input": {"path": "discovery?key=d1"}},
    ]

    def post_group(self, name):
        return json.loads(self.CONFIGS[name].read_text())["hooks"]["PostToolUse"][0]

    def test_matcher_is_shell_and_instance_writes_only(self):
        for name in self.CONFIGS:
            matcher = self.post_group(name)["matcher"]
            self.assertEqual(matcher, POST_MATCHER, name)
            pattern = re.compile(matcher)
            for tool in ("Bash", "mcp__foundry__read", "mcp__foundry__create",
                         "mcp__hamster__update", "mcp__foundry__message"):
                self.assertTrue(pattern.search(tool), (name, tool))
            for tool in ("Write", "Edit", "Read", "mcp__foundry__search",
                         "BashOutput"):
                self.assertFalse(pattern.search(tool), (name, tool))

    def run_command(self, name, payload, marker_minutes=None,
                    marker_dir=".hamster-oss", current_dir=False):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            if marker_minutes is not None:
                marker = root / marker_dir / ".shared"
                marker.parent.mkdir()
                marker.touch()
                at = dt.datetime.now().timestamp() - marker_minutes * 60
                os.utime(marker, (at, at))
            if current_dir:
                (root / ".hamster-oss").mkdir()

            script = root / "apps/studio/agent-kit/scripts/hooks.py"
            script.parent.mkdir(parents=True)
            script.write_text(FAKE_HOOKS)
            (root / "scripts").symlink_to(script.parent)
            sh(root, "git", "init", "-q")
            command = self.post_group(name)["hooks"][0]["command"]
            command = command.replace("{{HOOKS_PY}}", str(script))
            env = {**os.environ, "CLAUDE_PLUGIN_ROOT": str(root)}
            done = subprocess.run(["/bin/sh", "-c", command], cwd=root, env=env, text=True,
                                  input=json.dumps(payload), capture_output=True, timeout=10)
            self.assertEqual(done.returncode, 0, done.stderr)
            log = Path(str(script) + ".log")
            return json.loads(log.read_text()) if log.exists() else None

    def test_an_idle_marker_30_minutes_old_starts_python_for_a_quiet_call(self):
        quiet = self.QUIET[0]
        for name in self.CONFIGS:
            self.assertEqual(self.run_command(name, quiet, marker_minutes=31), quiet, name)
            self.assertIsNone(self.run_command(name, quiet, marker_minutes=5), name)
            with self.subTest(config=name):
                self.assertIsNone(self.run_command(name, quiet, 31, ".supabuild", current_dir=True))
                self.assertEqual(self.run_command(name, quiet, 31, ".supabuild"), quiet)
        os.environ["HAMSTER_OSS_IDLE_MINUTES"] = "2"
        try:
            for name in self.CONFIGS:
                self.assertEqual(self.run_command(name, quiet, marker_minutes=3), quiet, name)
        finally:
            del os.environ["HAMSTER_OSS_IDLE_MINUTES"]

    def test_prefilter_starts_python_only_when_the_call_can_matter(self):
        for name in self.CONFIGS:
            for payload in self.STARTS:
                self.assertEqual(self.run_command(name, payload), payload, (name, payload))
            for payload in self.QUIET:
                self.assertIsNone(self.run_command(name, payload), (name, payload))


class PreEditHookConfigTest(unittest.TestCase):
    """Every client's hooks run the pre-edit gate on its file-editing tools only."""

    GATES = {
        REPO / "apps/studio/agent-kit/claude/plugin/hooks/hooks.json": "claude",
        REPO / "apps/studio/agent-kit/codex/hooks.json": "codex",
        REPO / ".claude/settings.json": "claude",
        REPO / ".codex/hooks.json": "codex",
    }
    EDITS = {"claude": ["Edit", "Write", "MultiEdit", "NotebookEdit"],
             "codex": ["apply_patch", "Edit", "Write"]}

    def test_claude_and_codex_gate_their_edit_tools(self):
        for path, client in self.GATES.items():
            group = json.loads(path.read_text())["hooks"]["PreToolUse"][0]
            pattern = re.compile(group["matcher"])
            for tool in self.EDITS[client]:
                self.assertTrue(pattern.search(tool), (path, tool))
            for tool in ("Bash", "Read", "mcp__foundry__create"):
                self.assertFalse(pattern.search(tool), (path, tool))
            self.assertIn(f"pre --client {client}", group["hooks"][0]["command"])

    def test_cursor_and_antigravity_gate_their_edit_tools(self):
        for path in (REPO / ".cursor/hooks.json", REPO / "apps/studio/agent-kit/cursor/hooks.json"):
            config = json.loads(path.read_text())
            self.assertEqual(config["version"], 1)
            gate = config["hooks"]["preToolUse"][0]
            self.assertEqual(gate["matcher"], "Write")
            self.assertIn("pre --client cursor", gate["command"])
            self.assertEqual(set(config["hooks"]), {"sessionStart", "preToolUse", "stop"})
        for path in (REPO / ".agents/hooks.json", REPO / "apps/studio/agent-kit/antigravity/hooks.json"):
            (entry,) = json.loads(path.read_text()).values()
            gate = entry["PreToolUse"][0]
            pattern = re.compile(gate["matcher"])
            for tool in ("write_file", "edit_file", "write_to_file",
                         "replace_file_content", "multi_replace_file_content"):
                self.assertTrue(pattern.search(tool), (path, tool))
            for tool in ("view_file", "run_command"):
                self.assertFalse(pattern.search(tool), (path, tool))
            self.assertIn("pre --client antigravity", gate["hooks"][0]["command"])
            post = entry["PostToolUse"][0]
            post_pattern = re.compile(post["matcher"])
            for tool in ("run_command", "call_mcp_tool", "mcp__foundry__create", "mcp__foundry__read"):
                self.assertTrue(post_pattern.search(tool), (path, tool))
            for tool in ("read_file", "write_file"):
                self.assertFalse(post_pattern.search(tool), (path, tool))
            self.assertIn("post --client antigravity", post["hooks"][0]["command"])
            for marker in ("lesson-index", "exited with code", "lessons-pending", "fatal:", "npm ERR!"):
                self.assertIn(marker, post["hooks"][0]["command"], (path, marker))
            pre_inv = entry["PreInvocation"][0]
            self.assertEqual(pre_inv["type"], "command")
            self.assertIn("pre-inv --client antigravity", pre_inv["command"])
            self.assertIn(".pending-nudge.json", pre_inv["command"])


class PreFilterMarkersTest(unittest.TestCase):
    def test_every_post_pre_filter_passes_piped_failure_lines(self):
        """A piped failure exits 0, so only its output reaches the kit: every PostToolUse
        shell pre-filter must pass the failure lines the kit reads (Edwin's review)."""
        for path in (".claude/settings.json", ".codex/hooks.json", ".agents/hooks.json",
                     "apps/studio/agent-kit/claude/plugin/hooks/hooks.json",
                     "apps/studio/agent-kit/codex/hooks.json",
                     "apps/studio/agent-kit/antigravity/hooks.json"):
            text = (REPO / path).read_text()
            for marker in ("error:", "FAILED", "panicked at", "fatal:", "Traceback (most",
                           "npm ERR!"):
                self.assertIn(f"*'{marker}'*", text, (path, marker))


class KitTest(Base):
    def build(self):
        version_dir = hooks.kit_home(self.home) / "pending"
        result = build_kit.main(["--release", "r1", "--out", str(version_dir)])
        final = version_dir.parent / result["version"]
        version_dir.rename(final)
        return result["version"], final

    def kit_command(self, kit_dir, *args):
        if args and args[0] == "install" and "--url" not in args:
            args = (*args, "--url", URL)
        done = subprocess.run(
            [sys.executable, "-I", str(kit_dir / "scripts" / "hooks.py"), *args],
            capture_output=True, text=True, cwd=self.repo,
            env={**os.environ, "HOME": str(self.home)},
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_build_is_stable_and_names_no_instance(self):
        files = build_kit.source_files()
        one = build_kit.bundle(files, build_kit.kit_version(files, "r1"))
        two = build_kit.bundle(files, build_kit.kit_version(files, "r1"))
        self.assertEqual(one, two)
        self.assertNotIn("instance.json", one)
        self.assertNotIn("capy/mcp.json", one)
        self.assertNotIn("instance", json.loads(one["manifest.json"]))
        for name, data in one.items():
            self.assertNotIn(b"{{MCP_", data, name)
            if name.endswith(".json"):
                self.assertNotIn(b"mcpServers", data, name)
        plugin = json.loads(one["claude/plugin/.claude-plugin/plugin.json"])
        self.assertEqual(plugin["name"], "hamster-oss")
        self.assertIn("claude/plugin/skills/hamster-oss/SKILL.md", one)
        self.assertIn("claude/plugin/scripts/hooks.py", one)
        self.assertNotIn("scripts/hooks_test.py", one)
        self.assertNotIn("scripts/build_kit.py", one)

    def test_fast_register_with_client_matches_install_for_a_second_instance(self):
        _, kit_dir = self.build()
        burn = "https://theburn.tryhamster.dev/mcp"
        self.kit_command(kit_dir, "install", "--client", "capy", "--url", URL)
        # read / on a second instance: missing_instance, so the agent fast-registers.
        source = json.dumps({"provider": "our_git", "repositories": [
            {"fullName": "burn/app", "cloneUrl": "https://theburn.tryhamster.dev/git/burn/app.git"}]})
        done = subprocess.run(
            [sys.executable, "-I", str(kit_dir / "scripts" / "hooks.py"), "repos",
             "--client", "capy", "--url", burn],
            input=source, capture_output=True, text=True, cwd=self.repo,
            env={**os.environ, "HOME": str(self.home)})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.kit_command(kit_dir, "signed-in", "--client", "capy", "--url", burn)
        self.assertTrue(git_credential.configured("https://theburn.tryhamster.dev"))
        self.assertEqual(hooks.load_instances(self.home)[burn]["clients"], ["capy"])
        self.assertEqual(
            hooks.find_instance("capy", self.repo, self.home, burn), ("hamster-theburn", burn))
        # Without --client (older guidance), nothing is claimed for a client.
        hooks.main(["signed-in", "--url", "https://other.tryhamster.dev/mcp"], home=self.home)
        self.assertNotIn("https://other.tryhamster.dev/mcp", hooks.load_instances(self.home))

    def test_capy_plugin_repository_is_the_kits_capy_folder(self):
        files = build_kit.source_files()
        version = build_kit.kit_version(files, "r1")
        repo = build_kit.capy_plugin(files, version)
        built = build_kit.bundle(files, version)
        for name, data in repo.items():
            if name != "README.md":
                self.assertEqual(data, built[f"capy/{name}"], name)
        self.assertIn("skills/hamster-oss/SKILL.md", repo)
        self.assertIn("hooks.ts", repo)
        self.assertNotIn("mcp.json", repo)
        self.assertIn(b"install --client capy --url", repo["README.md"])
        hooks_ts = repo["hooks.ts"].decode()
        self.assertIn('"agent-kit", "current", "scripts", "hooks.py"', hooks_ts)
        self.assertNotIn("{{", hooks_ts)

    def test_install_registers_the_instance_it_is_given(self):
        _, kit_dir = self.build()
        burn = "https://theburn.tryhamster.dev/mcp"
        refused = self.kit_command(kit_dir, "install", "--client", "capy", "--url", "")
        self.assertEqual(refused["reason"], "url_required", refused)
        self.assertFalse(hooks.instances_path(self.home).exists())
        bad = self.kit_command(kit_dir, "install", "--client", "capy", "--url", "theburn")
        self.assertEqual(bad["reason"], "bad_url", bad)
        first = self.kit_command(kit_dir, "install", "--client", "capy", "--url", burn + "/")
        self.assertEqual(first["instance"], burn)
        self.assertIsNone(first["git"])
        self.assertEqual(list(hooks.load_instances(self.home)), [burn])
        # One known instance: an update without --url keeps it.
        again = self.kit_command(kit_dir, "install", "--client", "codex", "--url", "")
        self.assertEqual(again["instance"], burn)
        self.kit_command(kit_dir, "install", "--client", "capy", "--url", URL)
        self.assertEqual(sorted(hooks.load_instances(self.home)), [URL, burn])
        self.assertEqual(hooks.load_instances(self.home)[burn]["clients"], ["capy", "codex"])
        # Two known: refuse rather than guess.
        two = self.kit_command(kit_dir, "install", "--client", "codex", "--url", "")
        self.assertEqual(two["reason"], "url_required", two)
        self.assertEqual(two["known"], [URL, burn])
        self.assertEqual(
            hooks.find_instance("capy", self.repo, self.home, burn), ("hamster-theburn", burn))
        unknown = self.kit_command(kit_dir, "install", "--client", "windsurf")
        self.assertEqual(unknown["reason"], "unsupported", unknown)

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
        hooks.main(["repos", "--url", URL], io.StringIO(json.dumps(SOURCE)), self.home, NOW)
        report = self.kit_command(kit_dir, "doctor", "--client", "codex")
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["client_setup"], {"skill": True, "hooks": 4})
        self.assertEqual(report["installed"], version)
        git = report["git"][0]
        self.assertEqual((git["origin"], git["helper"], git["state"]),
                         ("https://foundry.tryhamster.com", True, "not_signed_in"))
        helpers = git_credential.configured("https://foundry.tryhamster.com")
        self.assertEqual(len(helpers), 2)  # the reset, then the kit's helper; no duplicates
        self.assertIn(f'"{current / "scripts" / "hooks.py"}" git-credential', helpers[1])
        self.kit_command(kit_dir, "uninstall", "--client", "codex")
        config = json.loads((self.home / ".codex" / "hooks.json").read_text())
        self.assertEqual(config, mine)
        self.assertEqual(git_credential.configured("https://foundry.tryhamster.com"), [])
        self.assertFalse((self.home / ".agents" / "skills" / "hamster-oss").exists())

    def test_cursor_and_antigravity_install_their_hooks_and_keep_the_persons(self):
        version, kit_dir = self.build()
        cursor = self.home / ".cursor" / "hooks.json"
        hooks._write_json(cursor, {"version": 1, "hooks": {"stop": [{"command": "mine"}]}})
        antigravity = self.home / ".gemini" / "config" / "hooks.json"
        hooks._write_json(antigravity, {"my-hook": {"Stop": [{"type": "command", "command": "mine"}]}})
        for client, path, skill, expected_hooks in (
                ("cursor", cursor, self.home / ".cursor" / "skills" / "hamster-oss", 3),
                ("antigravity", antigravity,
                 self.home / ".gemini" / "config" / "skills" / "hamster-oss", 5)):
            self.kit_command(kit_dir, "install", "--client", client)
            self.kit_command(kit_dir, "install", "--client", client)  # again: no duplicates
            text = path.read_text()
            self.assertEqual(text.count(f"pre --client {client}"), 1, text)
            if client == "antigravity":
                self.assertEqual(text.count("post --client antigravity"), 2, text)  # fast-path + idle branch
                self.assertEqual(text.count("pre-inv --client antigravity"), 1, text)
            self.assertIn("mine", text)
            self.assertTrue((skill / "SKILL.md").is_file())
            report = self.kit_command(kit_dir, "doctor", "--client", client)
            self.assertTrue(report["client_setup"]["skill"], report)
            self.assertEqual(report["client_setup"]["hooks"], expected_hooks, report)
            self.kit_command(kit_dir, "uninstall", "--client", client)
            self.assertNotIn("hamster-oss-kit", path.read_text())
            self.assertIn("mine", path.read_text())
            self.assertFalse(skill.exists())

    def test_antigravity_upgrade_over_four_hook_config_keeps_custom_hooks(self):
        version, kit_dir = self.build()
        antigravity = self.home / ".gemini" / "config" / "hooks.json"
        hooks._write_json(antigravity, {
            "my-custom": {"PreInvocation": [{"type": "command", "command": "my-custom-hook"}]},
            "hamster-oss-kit": {
                "SessionStart": [{"type": "command", "command": ": hamster-oss-kit; old start"}],
                "PreToolUse": [{"matcher": "^write_file$", "hooks": [{"type": "command", "command": ": hamster-oss-kit; old pre"}]}],
                "PostToolUse": [{"matcher": "^run_command$", "hooks": [{"type": "command", "command": ": hamster-oss-kit; old post"}]}],
                "Stop": [{"type": "command", "command": ": hamster-oss-kit; old stop"}],
            },
        })
        result = self.kit_command(kit_dir, "install", "--client", "antigravity")
        self.assertEqual(result["version"], version)
        config = json.loads(antigravity.read_text())
        self.assertIn("my-custom", config)
        self.assertEqual(config["my-custom"]["PreInvocation"][0]["command"], "my-custom-hook")
        self.assertIn("PreInvocation", config["hamster-oss-kit"])
        self.assertNotIn("old start", antigravity.read_text())
        report = self.kit_command(kit_dir, "doctor", "--client", "antigravity")
        self.assertTrue(report["client_setup"]["skill"], report)
        self.assertEqual(report["client_setup"]["hooks"], 5, report)

    def test_github_clone_needs_no_instance_helper_even_when_creation_is_available(self):
        _, kit_dir = self.build()
        origin = URL.removesuffix("/mcp")
        source = {"provider": "github", "ourGitCreationAvailable": True, "repositories": [
            {"provider": "github", "fullName": "acme/app",
             "cloneUrl": "https://github.com/acme/app.git"}]}
        self.kit_command(kit_dir, "install", "--client", "capy")
        self.assertEqual(git_credential.configured(origin), [])
        # An earlier kit always installed this pair. Keep the person's other settings.
        current = hooks.kit_home(self.home) / "current"
        git_credential.configure(origin, current / "scripts" / "hooks.py")
        key = f"credential.{origin}/git.username"
        sh(self.repo, "git", "config", "--global", key, "mine")
        hooks.main(["repos", "--client", "capy", "--url", URL],
                   io.StringIO(json.dumps(source)), self.home, NOW)
        self.assertEqual(git_credential.configured(origin), [])
        self.assertEqual(git_credential._git_config("--get", key).stdout.strip(), "mine")
        sh(self.repo, "git", "config", "--global", f"credential.{origin}/git.helper", "mine")
        self.kit_command(kit_dir, "install", "--client", "capy")
        report = self.kit_command(kit_dir, "doctor", "--client", "capy")
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["git"], [])
        self.kit_command(kit_dir, "uninstall", "--client", "capy")
        self.assertEqual(git_credential.configured(origin), ["mine"])

    def test_uninstall_clears_legacy_helper_before_github_sync(self):
        _, kit_dir = self.build()
        self.kit_command(kit_dir, "install", "--client", "capy")
        origin = URL.removesuffix("/mcp")
        script = hooks.kit_home(self.home) / "current" / "scripts" / "hooks.py"
        git_credential.configure(origin, script)
        # An older kit saved this list without syncing the helper to the provider.
        hooks.save_repositories(URL, {"provider": "github", "repositories": [
            {"fullName": "acme/app"}]}, self.home, NOW)
        self.assertTrue(git_credential.configured(origin))
        self.kit_command(kit_dir, "uninstall", "--client", "capy")
        self.assertEqual(git_credential.configured(origin), [])

    def test_capy_install_update_doctor_and_uninstall(self):
        version, kit_dir = self.build()
        plugin = self.home / ".capy" / "plugins" / "hamster-oss"
        installed = self.kit_command(kit_dir, "install", "--client", "capy")
        self.assertEqual(installed["client"], "capy")
        self.assertEqual(installed["version"], version)
        self.assertIsNone(installed["git"])
        self.assertEqual(installed["plugin"], str(plugin))
        self.assertTrue((plugin / "plugin.json").is_file())
        self.assertFalse((plugin / "mcp.json").exists())
        self.assertTrue((plugin / "hooks.ts").is_file())
        self.assertIn("gethamster/hamster-oss-capy-plugin", installed["next"])
        self.assertTrue((plugin / "skills" / "hamster-oss" / "SKILL.md").is_file())
        self.assertFalse((plugin / "skills" / "hamster-oss-coordinator").exists())

        manifest = json.loads((plugin / "plugin.json").read_text())
        self.assertEqual(manifest["version"], version)
        self.assertEqual(manifest["extensions"]["ai.capy"]["hooks"], "./hooks.ts")
        self.assertNotIn("recipes", manifest["extensions"]["ai.capy"])
        hooks_ts = (plugin / "hooks.ts").read_text()
        self.assertEqual(hooks_ts.encode(), (kit_dir / "capy" / "hooks.ts").read_bytes())
        self.assertNotIn(str(self.home), hooks_ts)
        for event_name in ("sessionStart", "userPrompt", "beforeTool", "afterTool", "stop"):
            self.assertIn(f"{event_name}:", hooks_ts)
        self.assertNotIn('match: ["bash"]', hooks_ts)
        self.assertIn("MCP_WRITE_TOOL", hooks_ts)

        # Idempotent re-install / update
        again = self.kit_command(kit_dir, "install", "--client", "capy")
        self.assertEqual(again["version"], version)
        self.assertEqual(
            hooks.find_instance("capy", self.repo, self.home, URL),
            ("hamster-foundry", URL),
        )

        report = self.kit_command(kit_dir, "doctor", "--client", "capy")
        self.assertTrue(report["ok"], report)
        self.assertEqual(
            report["client_setup"],
            {"plugin": True, "skill": True, "hooks": True},
        )
        self.assertEqual(report["git"], [])

        removed = self.kit_command(kit_dir, "uninstall", "--client", "capy")
        self.assertTrue(removed["uninstalled"], removed)
        self.assertFalse(plugin.exists())
        self.assertEqual(git_credential.configured("https://foundry.tryhamster.com"), [])
        self.assertIsNone(hooks.find_instance("capy", self.repo, self.home, URL))

    def test_omp_install_update_doctor_and_uninstall(self):
        version, kit_dir = self.build()
        for agent in (self.home / ".omp" / "agent", self.home / ".omp/profiles/work/agent"):
            with self.subTest(agent=agent):
                if "profiles" in agent.parts:
                    os.environ["PI_CODING_AGENT_DIR"] = str(agent)
                skill = agent / "skills" / "hamster-oss" / "SKILL.md"
                extension = agent / "extensions" / "hamster-oss.ts"
                extension.parent.mkdir(parents=True)
                other = extension.parent / "mine.ts"
                other.write_text("export default () => {};\n")
                servers = agent / "mcp.json"
                servers.write_text(json.dumps({"mcpServers": {"hamster-mine": {"url": URL}}}))
                before = (other.read_bytes(), servers.read_bytes())

                installed = self.kit_command(kit_dir, "install", "--client", "omp")
                self.assertEqual((installed["client"], installed["version"]), ("omp", version))
                self.assertTrue(skill.is_file())
                self.assertEqual(extension.read_bytes(),
                                 (kit_dir / "omp" / "hooks.ts").read_bytes())
                files = {p: p.read_bytes() for p in agent.rglob("*") if p.is_file()}
                self.kit_command(kit_dir, "install", "--client", "omp")
                self.assertEqual(
                    {p: p.read_bytes() for p in agent.rglob("*") if p.is_file()}, files)
                self.assertEqual(hooks.find_instance("omp", self.repo, self.home, URL),
                                 ("hamster-mine", URL))

                report = self.kit_command(kit_dir, "doctor", "--client", "omp")
                self.assertTrue(report["ok"], report)
                self.assertEqual(report["client_setup"], {"skill": True, "hooks": True})

                removed = self.kit_command(kit_dir, "uninstall", "--client", "omp")
                self.assertTrue(removed["uninstalled"], removed)
                self.assertFalse(skill.parent.exists())
                self.assertFalse(extension.exists())
                self.assertEqual((other.read_bytes(), servers.read_bytes()), before)

    @unittest.skipUnless(shutil.which("bun"), "OMP runs its extensions on Bun")
    def test_omp_extension_gates_patches_and_keeps_quiet_calls_off_python(self):
        """Drives omp/hooks.ts as OMP does, with a stand-in kit that logs each hook it runs."""
        script = self.home / ".hamster-oss/agent-kit/current/scripts/hooks.py"
        script.parent.mkdir(parents=True)
        log = self.home / "calls.jsonl"
        script.write_text(
            "import json, sys\n"
            f"open({str(log)!r}, 'a').write(json.dumps([sys.argv[1], json.load(sys.stdin)]) + '\\n')\n")
        driver = self.home / "driver.ts"
        driver.write_text("""
const on: Record<string, Function> = {};
(await import(process.argv[2])).default({ on: (name: string, run: Function) => (on[name] = run) });
const ctx = { cwd: process.argv[3], sessionManager: { getSessionId: () => "s1" } };
for (const [name, event] of JSON.parse(process.argv[4])) await on[name](event, ctx);
""")

        def calls(name, **event):
            log.unlink(missing_ok=True)
            subprocess.run(
                ["bun", str(driver), str(Path(hooks.__file__).parents[1] / "omp" / "hooks.ts"),
                 str(self.repo), json.dumps([[name, event]])],
                check=True, env={**os.environ, "HOME": str(self.home), "HAMSTER_OSS_HOME": ""})
            return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

        for patch in ("*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-a\n+b\n*** End Patch\n",
                      "*** Edit File: src/lib.rs\n*** Find\na\n*** Replace\nb\n"):
            [(event, payload)] = calls("tool_call", toolName="edit", input={"input": patch})
            self.assertEqual((event, hooks.edited_paths(payload, "omp")),
                             ("pre", [str(self.repo / "src/lib.rs")]))
        note = {"input": "*** Edit File: local://note.md\n*** Find\na\n*** Replace\nb\n"}
        [(_, payload)] = calls("tool_call", toolName="edit", input=note)
        self.assertIsNone(hooks.edited_paths(payload, "omp"))

        self.assertEqual(calls("tool_call", toolName="write", input={"path": "xd://lsp"}), [])
        for path in ("xd://../src/a.ts", f"file://{self.repo}/src/a.ts"):
            [(_, payload)] = calls("tool_call", toolName="write", input={"path": path})
            self.assertEqual(payload["tool_input"], {"filePaths": [path]})

        def ran(command, **event):
            return len(calls("tool_result", toolName="bash", input={"command": command}, **event))

        self.assertEqual(ran("ls"), 0)
        self.assertEqual(ran("ls", isError=True), 1)
        self.assertEqual(ran("cargo test | tail", content=[{"text": "test result: FAILED"}]), 1)
        self.assertEqual(ran("git push origin work"), 1)
        marker = self.repo / ".hamster-oss" / ".shared"
        marker.parent.mkdir(exist_ok=True)
        marker.touch()
        self.assertEqual(ran("ls"), 0)
        os.utime(marker, (0, 0))
        self.assertEqual(ran("ls"), 1)

    def test_omp_and_capy_share_one_quiet_path_filter(self):
        """OMP installs its extension as one file, so the filter is a copy of Capy's."""
        kit = Path(hooks.__file__).parents[1]
        capy, omp = (re.search(r"^const POST_TRIGGER =\s*(/.+/i);$",
                               (kit / client / "hooks.ts").read_text(), re.MULTILINE)[1]
                     for client in ("capy", "omp"))
        self.assertEqual(omp, capy)

    def test_capy_uninstall_removes_symlinked_plugin_dir(self):
        _, kit_dir = self.build()
        target = self.home / "external-capy-plugin"
        target.mkdir(parents=True)
        (target / "keep.txt").write_text("do not delete target\n")
        plugin = self.home / ".capy" / "plugins" / "hamster-oss"
        plugin.parent.mkdir(parents=True, exist_ok=True)
        plugin.symlink_to(target)
        removed = self.kit_command(kit_dir, "uninstall", "--client", "capy")
        self.assertTrue(removed["uninstalled"], removed)
        self.assertFalse(plugin.is_symlink())
        self.assertFalse(plugin.exists())
        self.assertTrue((target / "keep.txt").is_file())

    def test_an_update_keeps_the_version_before_and_removes_older_ones(self):
        base = hooks.kit_home(self.home)
        dirs = []
        for release in ("r1", "r2", "r3"):
            out = base / "pending"
            result = build_kit.main(["--release", release, "--out", str(out)])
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

    def test_claude_detection_handles_long_plugin_and_marketplace_output(self):
        version, kit_dir = self.build()
        fake_bin = Path(self.tmp.name) / "fake-bin"
        fake_bin.mkdir()
        log_path = Path(self.tmp.name) / "claude-calls.log"
        fake_claude = fake_bin / "claude"
        fake_claude.write_text(
            f"#!{sys.executable}\n"
            "import sys\n"
            f"with open({str(log_path)!r}, 'a') as f:\n"
            "    f.write(' '.join(sys.argv[1:]) + '\\n')\n"
            "args = sys.argv[1:]\n"
            "padding = '\\n'.join(f'other-entry-{{i:03d}} ' + 'x' * 50 for i in range(30))\n"
            "if args == ['plugin', 'marketplace', 'list']:\n"
            "    print('hamster-oss (local)\\n' + padding)\n"
            "elif args == ['plugin', 'list']:\n"
            "    print('hamster-oss@hamster-oss (enabled)\\n' + padding)\n"
            "else:\n"
            "    print('ok ' + 'y' * 1200)\n"
        )
        fake_claude.chmod(0o755)
        env = {**os.environ, "HOME": str(self.home), "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}"}
        done = subprocess.run(
            [sys.executable, "-I", str(kit_dir / "scripts" / "hooks.py"), "install", "--client", "claude",
             "--url", URL],
            capture_output=True, text=True, cwd=self.repo, env=env, check=True)
        result = json.loads(done.stdout)
        self.assertTrue(result["ok"], result)
        calls = log_path.read_text().splitlines()
        self.assertIn("plugin marketplace update hamster-oss", calls)
        self.assertNotIn(f"plugin marketplace add {hooks.kit_home(self.home) / 'current' / 'claude'}", calls)
        self.assertIn("plugin update hamster-oss@hamster-oss", calls)
        self.assertNotIn("plugin install hamster-oss@hamster-oss", calls)
        for step in result["steps"]:
            self.assertLessEqual(len(step["output"]), 800)

        doc = subprocess.run(
            [sys.executable, "-I", str(kit_dir / "scripts" / "hooks.py"), "doctor", "--client", "claude"],
            capture_output=True, text=True, cwd=self.repo, env=env, check=True)
        report = json.loads(doc.stdout)
        self.assertTrue(report["client_setup"]["plugin"], report)
        self.assertTrue(report["ok"], report)


class FakeStudio(BaseHTTPRequestHandler):
    """Studio's OAuth, revoke and Git routes, as far as the helper uses them."""

    def log_message(self, *args):
        pass

    def _send(self, status, body=b"{}"):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):  # noqa: N802
        studio = self.server.studio
        studio["probeAgent"] = self.headers.get("User-Agent")
        token = self.headers.get("Authorization", "")
        live = any(git_credential._basic(t) == token for t in studio["live"])
        if self.path.startswith("/git/"):
            studio["probes"].append(self.path)
            push = "git-receive-pack" in self.path
            self._send(401 if not live else 403 if push and studio["readOnly"] else 200)
        else:
            self._send(404)

    def do_POST(self):  # noqa: N802
        studio = self.server.studio
        studio["formAgent"] = self.headers.get("User-Agent")
        form = dict(urllib.parse.parse_qsl(self.rfile.read(
            int(self.headers["Content-Length"])).decode()))
        if self.path == "/oauth/device_authorization":
            studio["deviceRequests"].append(form)
            body = {"device_code": "d" * 43, "user_code": "BCDF-GHJK",
                    "verification_uri": f"{studio['origin']}/device",
                    "verification_uri_complete": f"{studio['origin']}/device?user_code=BCDF-GHJK",
                    "expires_in": 600, "interval": 5}
            self._send(200, json.dumps(body).encode())
        elif self.path == "/oauth/token" and form.get("grant_type", "").endswith("device_code"):
            studio["devicePolls"].append(form)
            answer = studio["deviceAnswers"].pop(0) if studio["deviceAnswers"] else None
            if answer:
                self._send(400, json.dumps({"error": answer}).encode())
                return
            studio["tokenRequests"].append(form)
            issued = f"hog_t{len(studio['tokenRequests'])}"
            studio["live"].add(issued)
            body = {"access_token": issued, "token_type": "Bearer", "expires_in": 2592000,
                    "scope": "git:write"}
            self._send(200, json.dumps(body).encode())
        elif self.path == "/oauth/token":
            studio["tokenRequests"].append(form)
            issued = f"hog_t{len(studio['tokenRequests'])}"
            studio["live"].add(issued)
            body = {"access_token": issued, "token_type": "Bearer", "expires_in": 2592000,
                    "scope": "git:write"}
            self._send(200, json.dumps(body).encode())
        elif self.path == "/oauth/revoke":
            studio["live"].discard(form.get("token"))
            self._send(200)
        else:
            self._send(404)


class GitCredentialTest(Base):
    def setUp(self):
        super().setUp()
        os.environ["HAMSTER_OSS_HOME"] = str(self.home / ".hamster-oss")
        self.server = HTTPServer(("127.0.0.1", 0), FakeStudio)
        self.studio = {"live": set(), "tokenRequests": [], "probes": [], "readOnly": False,
                       "approvals": [], "deviceRequests": [], "devicePolls": [],
                       "deviceAnswers": []}
        self.server.studio = self.studio
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.origin = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.studio["origin"] = self.origin
        self.host = self.origin.split("://")[1]
        self.store = git_credential.FileStore()
        self.quiet = git_credential._say
        git_credential._say = lambda text: None

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        git_credential._say = self.quiet
        super().tearDown()

    def approve(self, url):
        """The member approves in the browser: Studio redirects to the loopback callback."""
        query = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(url).query))
        self.studio["approvals"].append(query)
        back = query["redirect_uri"] + "?" + urllib.parse.urlencode(
            {"code": "c" * 43, "state": query["state"], "iss": self.origin})
        threading.Thread(target=lambda: urllib.request.urlopen(back, timeout=5).read()).start()
        return True

    def get(self, host=None):
        out = io.StringIO()
        request = f"protocol=http\nhost={host or self.host}\n\n"
        approve = lambda origin: git_credential.browser_approval(  # noqa: E731
            origin, open_browser=self.approve, seconds=5)
        git_credential.credential("get", self.origin, io.StringIO(request), out, self.store,
                                  approve=approve)
        return dict(line.split("=", 1) for line in out.getvalue().splitlines())

    def test_first_get_approves_in_the_browser_then_reuses_the_token(self):
        first = self.get()
        self.assertEqual((first["username"], first["password"]), ("hamster-oss", "hog_t1"))
        approval = self.studio["approvals"][0]
        self.assertEqual((approval["client_id"], approval["resource"], approval["scope"],
                          approval["code_challenge_method"]),
                         ("hamster-git", self.origin + "/git", "git:write", "S256"))
        self.assertTrue(approval["redirect_uri"].startswith("http://127.0.0.1:"))
        self.assertTrue(approval["label"])
        exchange = self.studio["tokenRequests"][0]
        self.assertEqual(git_credential.base64.urlsafe_b64encode(git_credential.hashlib.sha256(
            exchange["code_verifier"].encode()).digest()).rstrip(b"=").decode(),
            approval["code_challenge"])
        self.assertEqual((exchange["redirect_uri"], exchange["resource"]),
                         (approval["redirect_uri"], self.origin + "/git"))
        self.assertEqual(self.get()["password"], "hog_t1")  # no second approval
        self.assertEqual(self.studio["formAgent"], "hamster-git/1.0")
        self.assertEqual(self.studio["probeAgent"], "hamster-git/1.0")
        self.assertEqual(len(self.studio["approvals"]), 1)
        self.assertEqual(oct(self.store.path.stat().st_mode & 0o777), "0o600")
        self.assertEqual(self.get(host="elsewhere.example"), {})  # another host: nothing

    def test_a_revoked_or_expired_token_approves_again(self):
        self.get()
        self.studio["live"].clear()  # revoked in Settings
        self.assertEqual(self.get()["password"], "hog_t2")
        record = self.store.get(self.origin)
        self.store.put(self.origin, {**record, "expiresAt": 1})  # 30 days later
        self.assertEqual(self.get()["password"], "hog_t3")
        self.assertEqual(len(self.studio["approvals"]), 3)

    def test_no_browser_answers_nothing_and_erase_forgets_the_failed_token(self):
        os.environ["HAMSTER_OSS_GIT_NO_BROWSER"] = "1"
        self.assertEqual(self.get(), {})
        del os.environ["HAMSTER_OSS_GIT_NO_BROWSER"]
        token = self.get()["password"]
        git_credential.credential("erase", self.origin, io.StringIO(
            f"protocol=http\nhost={self.host}\npassword=other\n\n"), io.StringIO(), self.store)
        self.assertIsNotNone(self.store.get(self.origin))  # not the stored token: kept
        git_credential.credential("erase", self.origin, io.StringIO(
            f"protocol=http\nhost={self.host}\npassword={token}\n\n"), io.StringIO(), self.store)
        self.assertIsNone(self.store.get(self.origin))

    def device_get(self, open_browser=lambda url: False, environ=None):
        """A `get` through the real sign-in choice, with no waiting between polls."""
        out = io.StringIO()
        waits = []
        approve = lambda origin: git_credential.sign_in(  # noqa: E731
            origin, open_browser=open_browser, sleep=waits.append)
        with mock.patch.dict(os.environ, environ or {}):
            git_credential.credential("get", self.origin, io.StringIO(
                f"protocol=http\nhost={self.host}\n\n"), out, self.store, approve=approve)
        return dict(line.split("=", 1) for line in out.getvalue().splitlines()), waits

    def test_a_headless_machine_signs_in_with_a_device_code(self):
        self.studio["deviceAnswers"] = ["authorization_pending", "slow_down"]
        opened = []
        answer, waits = self.device_get(open_browser=opened.append,
                                        environ={"SSH_CONNECTION": "10.0.0.1 22 10.0.0.2 22"})
        self.assertEqual(answer["password"], "hog_t1")
        self.assertEqual(opened, [])  # never opened a browser over SSH
        asked = self.studio["deviceRequests"][0]
        self.assertEqual((asked["client_id"], asked["scope"], asked["resource"]),
                         ("hamster-git", "git:write", self.origin + "/git"))
        self.assertTrue(asked["label"])
        self.assertEqual(waits, [5, 5, 10])  # slow_down adds five seconds
        self.assertEqual({p["device_code"] for p in self.studio["devicePolls"]}, {"d" * 43})
        self.assertEqual(self.store.get(self.origin)["token"], "hog_t1")

    def test_no_browser_falls_back_to_the_device_sign_in(self):
        answer, _ = self.device_get(environ={"HAMSTER_OSS_GIT_SIGN_IN": "browser"})
        self.assertEqual(answer["password"], "hog_t1")
        self.assertEqual(len(self.studio["deviceRequests"]), 1)

    def test_a_denied_device_code_answers_nothing(self):
        self.studio["deviceAnswers"] = ["access_denied"]
        with self.assertRaises(git_credential.HelperError):
            self.device_get(environ={"HAMSTER_OSS_GIT_SIGN_IN": "device"})
        self.assertIsNone(self.store.get(self.origin))

    def test_headless_detection(self):
        headless = git_credential.headless
        self.assertTrue(headless({"SSH_TTY": "/dev/pts/0"}, "Darwin"))
        self.assertTrue(headless({}, "Linux"))
        self.assertFalse(headless({"DISPLAY": ":0"}, "Linux"))
        self.assertFalse(headless({}, "Darwin"))
        self.assertTrue(headless({"HAMSTER_OSS_GIT_SIGN_IN": "device"}, "Darwin"))
        self.assertFalse(headless({"HAMSTER_OSS_GIT_SIGN_IN": "browser", "SSH_TTY": "x"}, "Linux"))

    def test_git_runs_the_configured_helper_and_logout_revokes(self):
        self.get()
        git_credential.configure(self.origin, Path(hooks.__file__))
        done = subprocess.run(
            ["git", "credential", "fill"], input=f"url={self.origin}/git/a/b.git\n\n",
            capture_output=True, text=True, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("password=hog_t1", done.stdout)
        result = hooks.git_main(["git-logout", "--origin", self.origin])
        self.assertEqual((result["hadToken"], result["revoked"]), (True, True))
        self.assertEqual(self.studio["live"], set())
        self.assertIsNone(self.store.get(self.origin))

    def doctor(self, ls_remote=None):
        url = f"{self.origin}/mcp"
        hooks._write_json(hooks.instances_path(self.home), {url: {"repositories": [
            {"fullName": "a/b", "provider": "our_git", "cloneUrl": f"{self.origin}/git/a/b.git"}]}})
        listed = ls_remote or (lambda clone_url: {"ok": True, "detail": ""})
        return kit_module().git_check(self.origin, self.home, ls_remote=listed)

    def test_doctor_reports_each_state(self):
        self.assertEqual(self.doctor()["state"], "not_configured")
        git_credential.configure(self.origin, Path(hooks.__file__))
        self.assertEqual(self.doctor()["state"], "not_signed_in")
        self.get()
        report = self.doctor()
        self.assertEqual((report["state"], report["canPush"], report["lsRemote"]["ok"]),
                         ("ok", True, True))
        self.studio["readOnly"] = True
        self.assertIn("Write Git", self.doctor()["next"])
        revoked = lambda url: (self.store.delete(self.origin), {"ok": False, "detail": "401"})[1]  # noqa: E731
        revoked_report = self.doctor(revoked)
        self.assertEqual(revoked_report["state"], "revoked")
        self.assertIn("Hamster", revoked_report["next"])
        self.assertNotIn("Studio", revoked_report["next"])
        self.get()
        self.store.put(self.origin, {**self.store.get(self.origin), "expiresAt": 1})
        self.assertEqual(self.doctor()["state"], "expired")


class AntigravityTest(Base):
    """End-to-end coverage of Antigravity CLI/IDE configs, MCP serverUrl, pre/post/stop hooks."""

    THREAD = "7c8a8c62-3702-4e2b-b008-5703e387854a"

    def setUp(self):
        super().setUp()
        self.link_project()

    def connect(self, folder="config", key="serverUrl", disabled=False):
        path = self.home / ".gemini" / folder / "mcp_config.json"
        server = {key: URL}
        if disabled:
            server["disabled"] = True
        hooks._write_json(path, {"mcpServers": {"foundry": server}})
        return path

    def agy(self, event, payload, now=NOW):
        return hooks.main(
            [event, "--client", "antigravity"],
            io.StringIO(json.dumps({"cwd": str(self.repo), **payload})),
            self.home, now, lambda origin: None,
        )

    def test_mcp_detection_reads_serverUrl_and_url_in_config_and_legacy_paths(self):
        # Global ~/.gemini/config/mcp_config.json with serverUrl
        cfg = self.connect(folder="config", key="serverUrl")
        self.assertEqual(hooks.find_instance("antigravity", self.repo, self.home, URL),
                         ("foundry", URL))
        start = self.agy("start", {"conversationId": "conv-1"})
        msg = start["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("Hamster instance 'foundry'", msg)
        self.assertNotIn("not connected", msg)
        self.assertNotIn("Supabuild", msg)
        # Disabled server is ignored
        self.connect(folder="config", key="serverUrl", disabled=True)
        self.assertIsNone(hooks.find_instance("antigravity", self.repo, self.home, URL))
        cfg.unlink()
        # Global ~/.gemini/config/mcp_config.json with url
        cfg = self.connect(folder="config", key="url")
        self.assertEqual(hooks.find_instance("antigravity", self.repo, self.home, URL),
                         ("foundry", URL))
        cfg.unlink()
        # Legacy ~/.gemini/antigravity/mcp_config.json with serverUrl
        self.connect(folder="antigravity", key="serverUrl")
        self.assertEqual(hooks.find_instance("antigravity", self.repo, self.home, URL),
                         ("foundry", URL))

    def test_pre_gates_agy_cli_and_ide_edit_tools(self):
        self.connect()
        for tool, arg_key in (("write_file", "Path"), ("edit_file", "Path"),
                              ("write_to_file", "TargetFile"),
                              ("replace_file_content", "TargetFile"),
                              ("multi_replace_file_content", "TargetFile")):
            res = self.agy("pre", {"toolCall": {
                "name": tool, "args": {arg_key: str(self.repo / "src/main.rs")}}})
            self.assertEqual(res["decision"], "deny", tool)
            self.assertIn("threads/overlaps", res["reason"])
            # Work file is always allowed
            ok = self.agy("pre", {"toolCall": {
                "name": tool, "args": {arg_key: str(self.repo / ".hamster-oss/work.md")}}})
            self.assertIsNone(ok, tool)
        # Once joined, edits pass
        self.write(".hamster-oss/work.md",
                   f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={self.THREAD}\njoined: yes\n")
        self.assertIsNone(self.agy("pre", {"toolCall": {
            "name": "edit_file", "args": {"Path": str(self.repo / "src/main.rs")}}}))

    def test_post_tracks_join_share_proposal_commit_media_and_idle(self):
        self.connect()
        work_path = self.write(
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={self.THREAD}\n",
        )
        # Failed call_mcp_tool (error set) does not mark joined
        self.agy("post", {
            "toolCall": {"name": "call_mcp_tool", "args": {
                "ServerName": "foundry", "ToolName": "create",
                "Arguments": {"path": f"threads/{self.THREAD}/participants?key=k1", "body": "working"}}},
            "error": "unauthorized",
        })
        self.assertNotIn("joined: yes", work_path.read_text())
        # Successful call_mcp_tool join records joined: yes
        self.agy("post", {
            "toolCall": {"name": "call_mcp_tool", "args": {
                "ServerName": "foundry", "ToolName": "create",
                "Arguments": {"path": f"threads/{self.THREAD}/participants?key=k1", "body": "working"}}},
        })
        self.assertIn("joined: yes", work_path.read_text())
        # Successful call_mcp_tool comment records last-shared
        self.agy("post", {
            "toolCall": {"name": "call_mcp_tool", "args": {
                "ServerName": "foundry", "ToolName": "create",
                "Arguments": {"path": f"threads/{self.THREAD}/comments?key=k2", "body": "Done."}}},
        }, now=NOW + dt.timedelta(minutes=5))
        self.assertIn("last-shared:", work_path.read_text())
        # Successful decision proposal records proposed
        self.agy("post", {
            "toolCall": {"name": "call_mcp_tool", "args": {
                "ServerName": "foundry", "ToolName": "create",
                "Arguments": {"path": f"knowledge/decisions/x.md?key=k3&thread={self.THREAD}",
                              "body": "---\ntype: decision\n---\n# Choice\n"}}},
        }, now=NOW + dt.timedelta(minutes=6))
        self.assertIn("proposed:", work_path.read_text())
        # Commit via run_command triggers commit nudge and returns Antigravity's {} contract
        self.write("src/app.py", "print(1)\n")
        sh(self.repo, "git", "add", "src/app.py")
        sh(self.repo, "git", "commit", "-q", "-m", "feat: app")
        later = dt.datetime.now(dt.timezone.utc) + dt.timedelta(minutes=15)
        payload = {"cwd": str(self.repo), "toolCall": {
            "name": "run_command", "args": {"CommandLine": "git commit -m 'feat: app'"}}}
        nudge = hooks.post_context("antigravity", self.repo, self.home, later, payload)
        self.assertIn("committed on a branch", nudge or "")
        # Fresh commit on a clean progress state via main() returns {} (Antigravity PostToolUse contract)
        (self.repo / ".hamster-oss" / hooks.PROGRESS_FILE).unlink()
        self.assertEqual(self.agy("post", payload, now=later), {})
        # Fresh screenshot via run_command triggers media nudge
        media_at = later + dt.timedelta(minutes=11)
        shot = self.write("shot.png", "png")
        os.utime(shot, (media_at.timestamp(), media_at.timestamp()))
        media_payload = {"cwd": str(self.repo), "toolCall": {
            "name": "run_command", "args": {"CommandLine": "cp /tmp/a.png shot.png"}}}
        media_nudge = hooks.post_context("antigravity", self.repo, self.home,
                                         media_at, media_payload)
        self.assertIn("shot.png", media_nudge or "")
        self.assertIn("scripts/media.py describe <file>", media_nudge or "")
        # Idle marker older than IDLE_MINUTES triggers idle nudge
        idle_at = later + dt.timedelta(minutes=60)
        idle_nudge = hooks.post_context("antigravity", self.repo, self.home, idle_at,
                                        {"cwd": str(self.repo), "toolCall": {
                                            "name": "run_command", "args": {"CommandLine": "ls"}}})
        self.assertIn("nothing from this session has reached the thread", idle_nudge or "")

    def test_stop_respects_continuationActive_and_conversationId(self):
        self.connect()
        self.write(
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={self.THREAD}\njoined: yes\n",
        )
        self.write("src/app.py", "print(1)\n")
        sh(self.repo, "git", "add", "src/app.py")
        sh(self.repo, "git", "commit", "-q", "-m", "feat: app")
        # continuationActive: true stops immediately (no infinite loop)
        self.assertIsNone(self.agy("stop", {"conversationId": "conv-a", "continuationActive": True}))
        # First stop in conv-a asks to continue
        first = self.agy("stop", {"conversationId": "conv-a", "continuationActive": False})
        self.assertEqual(first["decision"], "continue")
        self.assertIn("Nothing from this session reached the thread", first["reason"])
        # Second stop in same conv-a is deduped by conversationId
        self.assertIsNone(self.agy("stop", {"conversationId": "conv-a", "continuationActive": False}))
        # A different conversationId gets its own reminder
        other = self.agy("stop", {"conversationId": "conv-b", "continuationActive": False})
        self.assertEqual(other["decision"], "continue")

    def test_antigravity_post_enqueues_pending_nudge(self):
        self.connect()
        self.write(
            ".hamster-oss/work.md",
            f"# Idea\nscale: feature\nthread: https://foundry.tryhamster.com/#thread={self.THREAD}\njoined: yes\n",
        )
        self.write("src/app.py", "print(1)\n")
        sh(self.repo, "git", "add", "src/app.py")
        sh(self.repo, "git", "commit", "-q", "-m", "feat: app")
        later = dt.datetime.now(dt.timezone.utc) + dt.timedelta(minutes=15)
        result = self.agy("post", {
            "conversationId": "conv-parent",
            "toolCall": {"name": "run_command", "args": {"CommandLine": "git commit -m 'feat: app'"}},
        }, now=later)
        self.assertEqual(result, {})
        staged_path = self.repo / ".hamster-oss" / hooks.PENDING_NUDGE_FILE
        self.assertTrue(staged_path.is_file())
        staged = json.loads(staged_path.read_text())
        self.assertEqual(staged["conversationId"], "conv-parent")
        self.assertIn("committed on a branch", staged["nudge"])
        self.assertEqual(staged["enqueuedAt"], hooks.stamp(later))

    def test_antigravity_pre_inv_pops_and_injects_system_message(self):
        self.write(
            ".hamster-oss/.pending-nudge.json",
            json.dumps({
                "conversationId": "conv-parent",
                "nudge": "Progress (hamster-oss skill): Share a short comment on the thread.",
                "enqueuedAt": "2026-12-09T05:00:00Z",
            }),
        )
        out = self.agy("pre-inv", {"conversationId": "conv-parent"})
        self.assertEqual(out, {
            "injectSteps": [{
                "systemMessage": {
                    "systemMessage": "Progress (hamster-oss skill): Share a short comment on the thread.",
                }
            }],
            "terminationBehavior": "",
        })
        self.assertFalse((self.repo / ".hamster-oss" / hooks.PENDING_NUDGE_FILE).exists())
        # Follow-up invocation returns {} with no duplicate injection
        self.assertEqual(self.agy("pre-inv", {"conversationId": "conv-parent"}), {})

    def test_antigravity_pre_inv_skips_subagent_conversation(self):
        staged_path = self.repo / ".hamster-oss" / hooks.PENDING_NUDGE_FILE
        self.write(
            ".hamster-oss/.pending-nudge.json",
            json.dumps({
                "conversationId": "conv-parent",
                "nudge": "Progress (hamster-oss skill): Parent nudge.",
                "enqueuedAt": "2026-12-09T05:00:00Z",
            }),
        )
        # Subagent with a different conversationId must NOT steal or unlink the parent's nudge
        self.assertEqual(self.agy("pre-inv", {"conversationId": "conv-subagent"}), {})
        self.assertTrue(staged_path.is_file())
        # Parent still receives it on its next invocation
        out = self.agy("pre-inv", {"conversationId": "conv-parent"})
        self.assertEqual(
            out["injectSteps"][0]["systemMessage"]["systemMessage"],
            "Progress (hamster-oss skill): Parent nudge.",
        )
        self.assertFalse(staged_path.exists())

    def test_antigravity_pre_inv_fast_path_noop(self):
        # Without .pending-nudge.json, pre-inv returns {} without calling git/repo_root
        real_repo_root = hooks.repo_root
        def fail_repo_root(*_a, **_kw):
            raise AssertionError("pre-inv must not call repo_root on fast-path noop")
        hooks.repo_root = fail_repo_root
        try:
            self.assertEqual(self.agy("pre-inv", {"conversationId": "conv-parent"}), {})
        finally:
            hooks.repo_root = real_repo_root
        # Also verify the shell fast-path command in both hooks.json files returns {} with no python/git
        for path in (REPO / ".agents/hooks.json", REPO / "apps/studio/agent-kit/antigravity/hooks.json"):
            (entry,) = json.loads(path.read_text()).values()
            cmd = entry["PreInvocation"][0]["command"].replace("{{HOOKS_PY}}", "/nonexistent/hooks.py")
            done = subprocess.run(
                ["sh", "-c", cmd],
                input=json.dumps({"conversationId": "conv-parent", "cwd": str(self.repo)}),
                text=True, capture_output=True, cwd=self.home,  # PWD differs from repo cwd, like ~/.gemini/config
                env={"PATH": "/usr/bin:/bin"},  # no python3/git needed on idle fast path
            )
            self.assertEqual(done.returncode, 0, (path, done.stderr))
            self.assertEqual(json.loads(done.stdout), {}, (path, done.stdout))
        # And when .pending-nudge.json exists, antigravity/hooks.json finds it via stdin cwd even when PWD != repo
        self.write(
            ".hamster-oss/.pending-nudge.json",
            json.dumps({"conversationId": "conv-parent", "nudge": "Progress: hello", "enqueuedAt": "2026-12-09T05:00:00Z"}),
        )
        (entry,) = json.loads((REPO / "apps/studio/agent-kit/antigravity/hooks.json").read_text()).values()
        cmd = entry["PreInvocation"][0]["command"].replace("{{HOOKS_PY}}", str(Path(hooks.__file__)))
        done = subprocess.run(
            ["sh", "-c", cmd],
            input=json.dumps({"conversationId": "conv-parent", "cwd": str(self.repo)}),
            text=True, capture_output=True, cwd=self.home,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        out = json.loads(done.stdout)
        self.assertEqual(out["injectSteps"][0]["systemMessage"]["systemMessage"], "Progress: hello")
        self.assertEqual(out["terminationBehavior"], "")
        self.assertFalse((self.repo / ".hamster-oss" / hooks.PENDING_NUDGE_FILE).exists())


class CapyHooksTest(unittest.TestCase):
    """Capy native hook event payloads and return shapes."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name) / "home"
        self.home.mkdir()
        self.repo = Path(self.tmp.name) / "repo"
        self.repo.mkdir()
        sh(self.repo, "git", "init", "-q", "-b", "main")
        sh(self.repo, "git", "remote", "add", "origin",
           "https://foundry.tryhamster.com/git/acme/app.git")
        sh(self.repo, "git", "config", "user.email", "test@example.com")
        sh(self.repo, "git", "config", "user.name", "Test")
        (self.repo / "a.txt").write_text("base\n")
        sh(self.repo, "git", "add", "a.txt")
        sh(self.repo, "git", "commit", "-q", "-m", "init")
        sh(self.repo, "git", "checkout", "-q", "-b", "feature/capy")
        self.now = dt.datetime.now(dt.timezone.utc) + dt.timedelta(minutes=15)
        hooks.save_repositories(
            URL,
            {"provider": "our_git", "repositories": [
                {"fullName": "acme/app", "cloneUrl": "https://foundry.tryhamster.com/git/acme/app.git"}
            ]},
            self.home,
            self.now,
        )
        plugin = self.home / ".capy" / "plugins" / "hamster-oss"
        hooks._write_json(plugin / "mcp.json", {"mcpServers": {"hamster-foundry": {"url": URL}}})

    def tearDown(self):
        self.tmp.cleanup()

    def run_capy(self, event, payload):
        return hooks.main(
            [event, "--client", "capy"],
            stdin=io.StringIO(json.dumps({"cwd": str(self.repo), **payload})),
            home=self.home,
            now=self.now,
            fetch=lambda _url: None,
        )

    def test_capy_five_hook_events(self):
        # 1. sessionStart -> {context}
        started = self.run_capy("start", {"source": "start", "threadCode": "APP-1"})
        self.assertIn("context", started)
        self.assertIn("hamster-foundry", started["context"])

        # 2. beforeTool -> {block} before join on edit/write/apply_patch, allows work file
        for payload in (
            {"tool": "edit", "input": {"filePath": str(self.repo / "a.txt"), "oldString": "base", "newString": "new"}},
            {"tool": "write", "input": {"filePath": str(self.repo / "b.txt"), "content": "hi"}},
            {"tool": "apply_patch", "input": {"patch": "", "filePaths": [str(self.repo / "a.txt")]}},
        ):
            blocked = self.run_capy("pre", payload)
            self.assertIn("block", blocked, payload)
            self.assertIn("joined", blocked["block"])
        self.assertIsNone(self.run_capy(
            "pre",
            {"tool": "write", "input": {"filePath": str(self.repo / ".hamster-oss" / "work.md"), "content": ""}},
        ))

        # Join the thread in work.md; beforeTool now allows edits
        work = self.repo / ".hamster-oss" / "work.md"
        work.parent.mkdir(exist_ok=True)
        work.write_text(
            "# Capy test\nscale: feature\nthread: https://foundry.tryhamster.com/threads/"
            "11111111-1111-1111-1111-111111111111\njoined: yes\nchange: none\ndecision: none\n"
        )
        self.assertIsNone(self.run_capy(
            "pre",
            {"tool": "edit", "input": {"filePath": str(self.repo / "a.txt")}},
        ))

        # 3. afterTool on bash git commit -> {context} directly
        (self.repo / "a.txt").write_text("changed\n")
        sh(self.repo, "git", "add", "a.txt")
        sh(self.repo, "git", "commit", "-q", "-m", "feat: change")
        posted = self.run_capy(
            "post",
            {"tool": "bash", "input": {"command": "git commit -m 'feat: change'"}, "isError": False, "summary": ""},
        )
        self.assertIn("context", posted)
        self.assertIn("Progress", posted["context"])

        # 4. userPrompt (pre-inv) -> pops staged nudge as {context}
        (self.repo / ".hamster-oss" / hooks.PENDING_NUDGE_FILE).write_text(json.dumps({
            "conversationId": "APP-1",
            "nudge": "Pending capy nudge",
            "enqueuedAt": "2026-12-10T12:00:00Z",
        }))
        prompted = self.run_capy("pre-inv", {"text": "continue", "threadCode": "APP-1"})
        self.assertEqual(prompted, {"context": "Pending capy nudge"})

        # 5. stop -> {block} on attempt 1, silent on attempt > 1
        stopped = self.run_capy("stop", {"session_id": "APP-1", "reason": "end_turn", "attempt": 1, "maxAttempts": 3})
        self.assertIn("block", stopped)
        self.assertIsNone(self.run_capy(
            "stop", {"session_id": "APP-1", "reason": "end_turn", "attempt": 2, "maxAttempts": 3}
        ))


class CapyWorkspaceTest(Base):
    """Capy device workspaces: a folder of checkouts that is not one itself."""

    THREAD = "11111111-1111-1111-1111-111111111111"

    def setUp(self):
        super().setUp()
        base = Path(self.tmp.name).resolve()
        self.ws = base / "ws"
        self.ws.mkdir()
        self.app = self.checkout("app", "https://foundry.tryhamster.com/git/acme/app.git")
        self.app2 = self.checkout("app2", "https://foundry.tryhamster.com/git/acme/app2.git")
        self.other = self.checkout("other", "https://github.com/acme/other.git")
        (self.ws / "plain").mkdir()
        (self.ws / "link").symlink_to(self.app)
        self.outside = self.checkout("outside", "https://foundry.tryhamster.com/git/acme/app.git",
                                     folder=base)
        (self.ws / "out").symlink_to(self.outside)
        sh(self.app, "git", "checkout", "-q", "-b", "feature/capy")
        self.now = dt.datetime.now(dt.timezone.utc) + dt.timedelta(minutes=15)
        hooks.save_repositories(URL, {"provider": "our_git",
            "studioUrl": URL.removesuffix("/mcp") + "/#settings/projects/demo/source", "repositories": [
            {"fullName": "acme/app", "cloneUrl": "https://foundry.tryhamster.com/git/acme/app.git"},
            {"fullName": "acme/app2", "repositoryId": "r2",
             "cloneUrl": "https://foundry.tryhamster.com/git/acme/app2.git"},
        ]}, self.home, self.now)
        plugin = self.home / ".capy" / "plugins" / "hamster-oss"
        hooks._write_json(plugin / "mcp.json", {"mcpServers": {"hamster-foundry": {"url": URL}}})

    def checkout(self, name, remote, folder=None):
        repo = (folder or self.ws) / name
        repo.mkdir()
        sh(repo, "git", "init", "-q", "-b", "main")
        sh(repo, "git", "remote", "add", "origin", remote)
        sh(repo, "git", "config", "user.email", "test@example.com")
        sh(repo, "git", "config", "user.name", "Test")
        (repo / "a.txt").write_text("base\n")
        sh(repo, "git", "add", "a.txt")
        sh(repo, "git", "commit", "-q", "-m", "init")
        return repo

    def run_capy(self, event, payload, client="capy"):
        return hooks.main(
            [event, "--client", client],
            stdin=io.StringIO(json.dumps({"cwd": str(self.ws), **payload})),
            home=self.home,
            now=self.now,
            fetch=lambda _url: None,
        )

    def edit(self, path):
        return self.run_capy("pre", {"tool": "edit", "input": {"filePath": str(path)}})

    def join(self, repo, thread=THREAD, joined="no"):
        work = repo / ".hamster-oss" / "work.md"
        work.parent.mkdir(exist_ok=True)
        work.write_text(f"# Work\nscale: feature\nthread: https://foundry.tryhamster.com/threads/"
                        f"{thread}\njoined: {joined}\nchange: none\ndecision: none\n")
        return work

    def test_start_announces_connected_instance_once_despite_corrupt_work(self):
        self.join(self.app).write_bytes(b"\xff")
        with mock.patch.object(hooks, "update_line", side_effect=AssertionError("version check")):
            context = self.run_capy("start", {"source": "start"})["context"]
        self.assertEqual(context.count("Hamster instance 'foundry'"), 1)
        self.assertIn("write no work-file lines", context)
        self.assertIn("inspect the matching open changes for that repository", context)
        self.assertIn("read its guidance first, check for waiting help", context)
        self.assertNotIn("repos --url", context)

    def test_start_prompts_once_for_stale_repository_list(self):
        self.now += dt.timedelta(days=2)
        context = self.run_capy("start", {"source": "start"})["context"]
        self.assertEqual(context.count("repos --url"), 1)

    def test_edit_matches_cache_only_in_the_checkout_that_owns_the_file(self):
        for root, name in ((self.app, "first"), (self.app2, "second")):
            self.join(root, joined="yes")
            (root / ".hamster-oss" / "lesson-index.json").write_text(json.dumps({"lessons": [{
                "id": name, "paths": ["src"], "fix": f"Use the {name} checkout's fix."}]}))
        context = self.edit("app2/src/a.txt")["context"]
        self.assertIn("Use the second checkout's fix.", context)
        self.assertNotIn("Use the first checkout's fix.", context)

    def test_batched_edit_shares_one_lesson_budget(self):
        for root, ids in ((self.app, ("first",)), (self.app2, ("second", "third"))):
            self.join(root, joined="yes")
            (root / ".hamster-oss" / "lesson-index.json").write_text(json.dumps({"lessons": [
                {"id": name, "paths": ["src"], "fix": name * 800} for name in ids]}))
        result = self.run_capy("pre", {"tool": "apply_patch", "input": {
            "filePaths": ["app/src/a.txt", "app2/src/b.txt"]}})
        self.assertEqual(result["context"].count("[Lesson "), 2)
        self.assertLessEqual(len(result["context"]), 1600)
        self.assertIn("[Lesson first", result["context"])
        self.assertIn("[Lesson second", result["context"])
        state = json.loads((self.app2 / ".hamster-oss" / "lessons-injected.json").read_text())
        self.assertEqual(state["injectedIds"], ["second"])

    def test_budget_deferred_lesson_matches_on_a_later_edit(self):
        for root, name, title in ((self.app, "first", "First"), (self.app2, "second", "X" * 700)):
            self.join(root, joined="yes")
            (root / ".hamster-oss" / "lesson-index.json").write_text(json.dumps({"lessons": [{
                "id": name, "paths": ["src"], "title": title, "fix": "x" * 800}]}))
        result = self.run_capy("pre", {"tool": "apply_patch", "input": {
            "filePaths": ["app/src/a.txt", "app2/src/b.txt"]}})
        self.assertIn("[Lesson first", result["context"])
        self.assertNotIn("[Lesson second", result["context"])
        self.assertIn("[Lesson second", self.edit("app2/src/b.txt")["context"])

    def test_start_skips_inaccessible_checkout(self):
        inaccessible = self.ws / "a-inaccessible" / ".git"
        inaccessible.parent.mkdir()
        exists = Path.exists

        def check(path):
            if path == inaccessible:
                raise PermissionError(path)
            return exists(path)

        with mock.patch.object(Path, "exists", check):
            context = self.run_capy("start", {"source": "start"})["context"]
        self.assertIn("Hamster instance 'foundry'", context)

    def test_start_names_every_github_checkout_of_one_instance(self):
        for name in ("web", "api"):
            self.checkout(name, f"https://github.com/acme/{name}.git")
        hooks.save_repositories(URL, {"provider": "github", "repositories": [
            {"provider": "github", "fullName": "acme/web"},
            {"provider": "github", "fullName": "acme/api"}]}, self.home, self.now)
        context = self.run_capy("start", {"source": "start"})["context"]
        self.assertEqual(context.count("Hamster instance 'foundry'"), 1)
        self.assertIn("openFiles=acme%2Fapi", context)
        self.assertIn("openFiles=acme%2Fweb", context)

    def test_edit_uses_contained_paths_and_allows_work_file_repair(self):
        self.join(self.app).write_bytes(b"\xff")
        self.assertIsNone(self.edit("app/a.txt"))
        for order in (["app/a.txt", "app2/a.txt"], ["app2/a.txt", "app/a.txt"]):
            result = self.run_capy("pre", {"tool": "apply_patch", "input": {"filePaths": order}})
            self.assertIn("In app2:", result["block"])
        self.assertIsNone(self.edit("app/.hamster-oss/work.md"))
        (self.app / ".hamster-oss" / "work.md").unlink()
        self.assertIsNone(self.edit("other/a.txt"))
        self.assertIsNone(self.edit("out/a.txt"))
        refusal = self.edit("app2/a.txt")["block"]
        self.assertIn("In app2:", refusal)
        self.assertIn("after a successful join, record 'joined: yes'", refusal)
        self.join(self.app, joined="yes")
        self.assertIsNone(self.edit("app/a.txt"))
        result = self.run_capy("pre", {"tool": "apply_patch", "input": {
            "filePaths": ["app/a.txt", "app2/a.txt", "out/a.txt"]}})
        self.assertIn("In app2:", result["block"])

    def test_workspace_never_records_join_receipts_or_runs_stop(self):
        work = self.join(self.app)
        for failed in (True, False):
            self.assertIsNone(self.run_capy("post", {"tool": "hamster-foundry.create",
                "input": {"path": f"threads/{self.THREAD}/participants?key=k"},
                "summary": "{}", "isError": failed}))
        self.assertIn("joined: no", work.read_text())
        self.assertIn("block", self.edit("app/a.txt"))
        self.assertIsNone(self.run_capy("stop", {"session_id": "APP-1"}))

    def test_disabled_and_unrelated_workspaces_stay_quiet(self):
        for repo in (self.app, self.app2):
            (repo / ".hamster-oss").mkdir()
            (repo / ".hamster-oss" / "off").touch()
        self.assertIsNone(self.run_capy("start", {"source": "start"}))
        self.assertIsNone(self.edit("app/a.txt"))
        self.assertFalse((self.app / ".hamster-oss" / ".gitignore").exists())


class OfflineCheckAndMarkerTest(unittest.TestCase):
    """Offline `hooks.py check` states and session-start active kit marker."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name) / "home"
        self.home.mkdir()
        self.repo = Path(self.tmp.name) / "repo"
        self.repo.mkdir()
        sh(self.repo, "git", "init", "-q", "-b", "feature/test")
        sh(self.repo, "git", "remote", "add", "origin", "https://github.com/acme/app.git")
        self.url = "https://foundry.tryhamster.com/mcp"
        self.other_url = "https://beta.tryhamster.dev/mcp"
        self.now = dt.datetime(2026, 12, 6, 12, 0, tzinfo=dt.timezone.utc)

    def tearDown(self):
        self.tmp.cleanup()

    def _write_kit(self, version, installed, instances):
        base = hooks.kit_home(self.home)
        ver_dir = base / version
        ver_dir.mkdir(parents=True, exist_ok=True)
        hooks._write_json(ver_dir / "manifest.json", {"version": version})
        current = base / "current"
        if current.is_symlink() or current.exists():
            current.unlink()
        current.symlink_to(ver_dir.name)
        hooks._write_json(base / "installed.json", installed)
        hooks._write_json(hooks.instances_path(self.home), instances)

    def check(self, argv):
        """The check's state for the named client, without its rows and next step."""
        res = hooks.main(argv, home=self.home)
        self.assertEqual([r["client"] for r in res["clients"]],
                         ["claude-code", "codex", "cursor", "antigravity", "capy", "omp"])
        return {k: res[k] for k in ("ok", "version", "installedVersion", "reason")}

    def test_check_has_a_row_per_shipped_client_and_refuses_an_unknown_one(self):
        self._write_kit("1.0.0+aaaa", {"capy": "1.0.0+aaaa", "codex": "0.9.0+zzzz"},
                        {self.url: {"name": "foundry", "repositories": ["acme/app"]}})
        res = hooks.main(["check", "--client", "capy", "--url", self.url], home=self.home)
        self.assertEqual(res["reason"], "ok", res)
        rows = {r["client"]: r for r in res["clients"]}
        self.assertEqual(rows["capy"]["state"], "installed")
        self.assertEqual(rows["capy"]["installedVersion"], "1.0.0+aaaa")
        self.assertIn(".capy/plugins/hamster-oss", rows["capy"]["location"])
        self.assertEqual(rows["codex"]["state"], "outdated")
        self.assertEqual(rows["cursor"]["state"], "not_installed")
        self.assertIn(f"install --client cursor --url {self.url}", rows["cursor"]["next"])
        missing = hooks.main(["check", "--client", "cursor", "--url", self.url], home=self.home)
        self.assertEqual(missing["reason"], "missing_client")
        self.assertIn(f"install --client cursor --url {self.url}", missing["next"])
        unknown = hooks.main(["check", "--client", "windsurf"], home=self.home)
        self.assertEqual((unknown["ok"], unknown["reason"]), (False, "unsupported"))
        self.assertEqual(unknown["supported"],
                         ["claude-code", "codex", "cursor", "antigravity", "capy", "omp"])
        # A hook named with an unknown client stays quiet instead of failing.
        self.assertIsNone(hooks.main(["start", "--client", "windsurf"], stdin=io.StringIO("{}"),
                                     home=self.home))

    def test_check_covers_all_offline_states_without_subprocesses(self):
        # 1. missing_kit on empty HOME
        res = self.check(["check", "--client", "claude", "--url", self.url, "--version", "1.0.0+aaaa"])
        self.assertEqual(res, {
            "ok": False,
            "version": "1.0.0+aaaa",
            "installedVersion": None,
            "reason": "missing_kit",
        })

        # 2. missing_client when kit is installed for codex only
        self._write_kit(
            "1.0.0+aaaa",
            {"codex": "1.0.0+aaaa"},
            {self.url: {"name": "foundry", "repositories": ["acme/app"]}},
        )
        res = self.check(["check", "--client", "claude-code", "--url", self.url, "--version", "1.0.0+aaaa"])
        self.assertEqual(res, {
            "ok": False,
            "version": "1.0.0+aaaa",
            "installedVersion": None,
            "reason": "missing_client",
        })

        # 3. outdated when expected version is newer
        self._write_kit(
            "1.0.0+aaaa",
            {"claude": "1.0.0+aaaa"},
            {self.url: {"name": "foundry", "repositories": ["acme/app"]}},
        )
        res = self.check(["check", "--client", "claude", "--url", self.url, "--version", "1.0.0+bbbb"])
        self.assertEqual(res, {
            "ok": False,
            "version": "1.0.0+bbbb",
            "installedVersion": "1.0.0+aaaa",
            "reason": "outdated",
        })

        # 4. missing_instance when checking a 2nd instance not in instances.json
        res = self.check(["check", "--client", "claude", "--url", self.other_url, "--version", "1.0.0+aaaa"])
        self.assertEqual(res, {
            "ok": False,
            "version": "1.0.0+aaaa",
            "installedVersion": "1.0.0+aaaa",
            "reason": "missing_instance",
        })

        # 4b. missing_repos when Session 1 install registered the instance without repos/refreshedAt
        self._write_kit(
            "1.0.0+aaaa",
            {"claude": "1.0.0+aaaa"},
            {self.url: {"name": "foundry", "kit": {"installed": "1.0.0+aaaa"}}},
        )
        res = self.check(["check", "--client", "claude", "--url", self.url, "--version", "1.0.0+aaaa"])
        self.assertEqual(res, {
            "ok": False,
            "version": "1.0.0+aaaa",
            "installedVersion": "1.0.0+aaaa",
            "reason": "missing_repos",
        })

        # 5. ok when installed, up to date, and instance repos registered (even if empty list)
        hooks.save_repositories(
            self.url,
            {"provider": "our_git", "repositories": []},
            self.home,
            self.now,
        )
        res = self.check(["check", "--client", "claude", "--url", self.url + "/", "--version", "1.0.0+aaaa"])
        self.assertEqual(res, {
            "ok": True,
            "version": "1.0.0+aaaa",
            "installedVersion": "1.0.0+aaaa",
            "reason": "ok",
        })

    def test_start_context_omits_active_marker_until_repos_registered(self):
        hooks._write_json(
            self.home / ".claude.json",
            {"mcpServers": {"foundry": {"type": "http", "url": self.url}}},
        )
        # Session 1 install registers the instance without repositories/refreshedAt.
        self._write_kit(
            "1.0.0+aaaa",
            {"claude": "1.0.0+aaaa"},
            {self.url: {"name": "foundry", "kit": {"installed": "1.0.0+aaaa"}}},
        )
        # Force repo on via .hamster-oss/on so start_context runs.
        (self.repo / ".hamster-oss").mkdir(parents=True, exist_ok=True)
        (self.repo / ".hamster-oss" / "on").write_text("")
        ctx = hooks.start_context("claude", self.repo, self.home, self.now, fetch=lambda *_: None)
        self.assertIsNotNone(ctx)
        self.assertNotIn(f"hamster-oss agent-kit 1.0.0+aaaa active ({self.url}).", ctx)

        # After Session 2 saves repos, the active marker appears.
        hooks.save_repositories(
            self.url,
            {"provider": "github", "repositories": [{"fullName": "acme/app"}]},
            self.home,
            self.now,
        )
        ctx_after = hooks.start_context("claude", self.repo, self.home, self.now, fetch=lambda *_: None)
        self.assertIsNotNone(ctx_after)
        self.assertIn(f"hamster-oss agent-kit 1.0.0+aaaa active ({self.url}).", ctx_after)

    def test_start_context_emits_active_kit_marker_when_installed_and_registered(self):
        hooks._write_json(
            self.home / ".claude.json",
            {"mcpServers": {"foundry": {"type": "http", "url": self.url}}},
        )
        self._write_kit(
            "1.0.0+aaaa",
            {"claude": "1.0.0+aaaa"},
            {},
        )
        hooks.save_repositories(
            self.url,
            {"provider": "github", "repositories": [{"fullName": "acme/app"}]},
            self.home,
            self.now,
        )
        ctx = hooks.start_context("claude", self.repo, self.home, self.now, fetch=lambda *_: None)
        self.assertIsNotNone(ctx)
        self.assertIn(f"hamster-oss agent-kit 1.0.0+aaaa active ({self.url}).", ctx)

    def test_start_context_active_kit_marker_strips_trailing_slash(self):
        trailing = self.url + "/"
        hooks._write_json(
            self.home / ".claude.json",
            {"mcpServers": {"foundry": {"type": "http", "url": trailing}}},
        )
        self._write_kit(
            "1.0.0+aaaa",
            {"claude": "1.0.0+aaaa"},
            {},
        )
        hooks.save_repositories(
            trailing,
            {"provider": "github", "repositories": [{"fullName": "acme/app"}]},
            self.home,
            self.now,
        )
        ctx = hooks.start_context("claude", self.repo, self.home, self.now, fetch=lambda *_: None)
        self.assertIsNotNone(ctx)
        self.assertIn(f"hamster-oss agent-kit 1.0.0+aaaa active ({self.url}).", ctx)
        self.assertNotIn(f"active ({trailing})", ctx)

    def test_github_repository_keeps_clone_url_and_id(self):
        hooks.save_repositories(
            self.url,
            {
                "provider": "github",
                "repositories": [
                    {
                        "fullName": "owner/repo",
                        "baseBranch": "main",
                        "provider": "github",
                        "repositoryId": "9",
                        "cloneUrl": "https://github.com/owner/repo.git",
                    }
                ],
            },
            self.home,
            self.now,
        )
        instances = hooks.load_instances(self.home)
        entry = instances[self.url]
        repo = entry["repositories"][0]
        self.assertEqual(repo["cloneUrl"], "https://github.com/owner/repo.git")
        self.assertEqual(repo["repositoryId"], "9")
        self.assertEqual(
            hooks.repository_keys(self.url, repo),
            {("github.com", "owner/repo")},
        )

    def test_close_out_covers_an_external_host(self):
        skill = (
            Path(__file__).resolve().parents[1] / "skills/hamster-oss/SKILL.md"
        ).read_text(encoding="utf-8")
        self.assertIn("gh pr create", skill)
        self.assertIn("&number=", skill)
        self.assertIn("&base=", skill)



class FakeReply(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()


INDEX = {"revision": "rev-1", "count": 2, "lessons": [
    {"id": "9ca2cbbe-0000-4000-8000-000000000001", "shortId": "9ca2cbbe",
     "path": "lessons/sqlite-lock.md", "title": "SQLite writer queue returns database is locked",
     "paths": ["apps/studio/server/src/knowledge_files"], "errors": ["database is locked"],
     "commands": ["cargo test"], "fix": "Serialize SQLite writes through the single writer queue."},
    {"id": "af1fd001-0000-4000-8000-000000000002", "shortId": "af1fd001",
     "path": "lessons/kata-symlink.md", "title": "Move to Kata refused with absolute symlink",
     "paths": ["apps/agent/src"], "errors": ["a path led outside of the filesystem"],
     "commands": ["docker run"], "fix": "Carry normalized absolute symlink targets as link text."},
]}


class LessonIndexRefreshTest(Base):
    """The session-start hook caches the lesson index itself with the member's Git token, so
    failing-command and first-edit triggers fire without the agent reading the index."""

    TOKEN = "hog_" + "a" * 43

    def setUp(self):
        super().setUp()
        self.connect_claude()
        self.link_project()
        self.requests = []
        self.answer = INDEX

    def sign_in_git(self, expires=None):
        git_credential.FileStore().put("https://foundry.tryhamster.com", {
            "token": self.TOKEN, "scope": "git:write",
            "expiresAt": int((expires or NOW + dt.timedelta(days=30)).timestamp())})

    def opener(self, request, timeout):
        self.requests.append((request.full_url, request.get_header("Authorization"), timeout))
        if isinstance(self.answer, Exception):
            raise self.answer
        return FakeReply(json.dumps(self.answer).encode())

    def start(self, client="claude", now=NOW):
        refresh = lambda root, url, home, at: hooks.refresh_lessons(  # noqa: E731
            root, url, home, at, opener=self.opener)
        return hooks.start_context(client, self.repo, self.home, now, refresh=refresh,
                                   fetch=lambda origin: None)

    def index(self):
        path = self.repo / ".hamster-oss" / "lesson-index.json"
        return json.loads(path.read_text()) if path.exists() else None

    def log(self):
        path = self.repo / ".hamster-oss" / "lessons.log"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def test_start_caches_the_index_and_both_triggers_fire(self):
        self.sign_in_git()
        self.assertIn("Hamster instance 'foundry'", self.start())
        self.assertEqual(len(self.requests), 1)
        url, auth, timeout = self.requests[0]
        self.assertTrue(url.startswith("https://foundry.tryhamster.com/agent-kit/lesson-index?"))
        self.assertIn("repository=gethamster%2Foss-system", url)
        self.assertNotIn("revision=", url)
        self.assertEqual(auth, git_credential._basic(self.TOKEN))
        self.assertLessEqual(timeout, 2)
        self.assertEqual(self.index()["revision"], "rev-1")
        self.assertEqual(len(self.index()["lessons"]), 2)

        # A failing command whose output names a lesson's error injects it, at most 2.
        out = self.run_hook("post", hook_event_name="PostToolUseFailure", tool_name="Bash",
                            tool_input={"command": "cargo test -p studio"},
                            error="Exit code 101\nError: database is locked")
        text = out["hookSpecificOutput"]["additionalContext"]
        self.assertIn("[Lesson 9ca2cbbe", text)
        self.assertIn("Serialize SQLite writes", text)
        self.assertNotIn("af1fd001", text)

        # The first edit in a lesson's code area injects it.
        self.write(".hamster-oss/work.md", "scale: small\n")
        out = self.run_hook("pre", tool_name="Edit",
                            tool_input={"file_path": str(self.repo / "apps/agent/src/run.rs")})
        text = out["hookSpecificOutput"]["additionalContext"]
        self.assertIn("[Lesson af1fd001", text)
        self.assertLessEqual(text.count("[Lesson "), 2)

        log = self.log()
        self.assertEqual([(e["event"], e.get("outcome") or e.get("kind")) for e in log],
                         [("index", "cached"), ("fired", "error"), ("fired", "path")])
        self.assertEqual(log[1]["lessonIds"], ["9ca2cbbe-0000-4000-8000-000000000001"])
        self.assertEqual(log[2]["lessonIds"], ["af1fd001-0000-4000-8000-000000000002"])
        self.assertNotIn(self.TOKEN, (self.repo / ".hamster-oss" / "lessons.log").read_text())

    def test_refresh_runs_once_per_window_and_sends_the_cached_revision(self):
        self.sign_in_git()
        self.start()
        self.start(now=NOW + dt.timedelta(minutes=5))
        self.assertEqual(len(self.requests), 1)
        self.answer = {"revision": "rev-1", "unchanged": True}
        self.start(now=NOW + dt.timedelta(minutes=11))
        self.assertEqual(len(self.requests), 2)
        self.assertIn("revision=rev-1", self.requests[1][0])
        self.assertEqual(len(self.index()["lessons"]), 2)
        self.assertEqual(self.log()[-1]["outcome"], "unchanged")
        self.answer = {**INDEX, "revision": "rev-2", "lessons": INDEX["lessons"][:1], "count": 1}
        self.start(now=NOW + dt.timedelta(minutes=22))
        self.assertEqual(self.index()["revision"], "rev-2")
        self.assertEqual(len(self.index()["lessons"]), 1)

    def test_every_client_refreshes_at_start(self):
        self.sign_in_git()
        for client in hooks.HOOK_CLIENTS:
            for name in ("lesson-index.json", "lesson-index-attempt.json"):
                (self.repo / ".hamster-oss" / name).unlink(missing_ok=True)
            self.start(client=client)
            self.assertIsNotNone(self.index(), client)
        self.assertEqual(len(self.requests), len(hooks.HOOK_CLIENTS))

    def test_no_sign_in_or_a_failure_never_blocks_the_session(self):
        self.assertIn("Hamster instance 'foundry'", self.start())
        self.assertEqual(self.requests, [])
        self.assertEqual(self.log()[-1]["outcome"], "no-git-sign-in")
        self.sign_in_git(expires=NOW + dt.timedelta(minutes=1))  # about to expire: not used
        self.start()
        self.assertEqual(self.requests, [])
        self.sign_in_git()
        for error, outcome in (
            (urllib.error.HTTPError("u", 404, "Not Found", {}, None), "refused"),
            (urllib.error.URLError("timed out"), "unreachable"),
        ):
            self.answer = error
            asked = len(self.requests)
            at = NOW + dt.timedelta(minutes=20 * (asked + 1))
            self.assertIn("Hamster instance 'foundry'", self.start(now=at))
            self.assertEqual(self.log()[-1]["outcome"], outcome)
            # A failed ask is not repeated at every session start: once per window.
            self.start(now=at + dt.timedelta(minutes=5))
            self.assertEqual(len(self.requests), asked + 1)
        self.assertIsNone(self.index())

    def test_antigravity_run_command_failure_fires_from_its_result(self):
        """Antigravity sends a command's output as `result` (seen in agy on 12 Dec 2026)."""
        self.sign_in_git()
        self.start(client="antigravity")
        payload = {
            "hookEventName": "PostToolUse", "error": "", "conversationId": "c1",
            "result": "Command exited with code 2.\n\nCommand output:\nError: database is locked\r\n",
            "toolCall": {"args": {"CommandLine": "cargo test -p studio"}, "name": "run_command"},
        }
        self.assertEqual(self.run_hook("post", client="antigravity", **payload), {})
        staged = json.loads((self.repo / ".hamster-oss" / ".pending-nudge.json").read_text())
        self.assertIn("[Lesson 9ca2cbbe", json.dumps(staged))
        self.assertEqual(self.log()[-1]["kind"], "error")
        passed = {**payload, "result": "Command exited with code 0.\n\nCommand output:\nerror: 0 found\r\n",
                  "toolCall": {"args": {"CommandLine": "cargo build"}, "name": "run_command"}}
        self.run_hook("post", client="antigravity", **passed)
        self.assertEqual(sum(1 for e in self.log() if e["event"] == "fired"), 1)

    def test_exit_code_words_inside_other_output_do_not_hide_a_failure(self):
        """Only Antigravity's leading header names the exit code; a step that printed
        "exited with code 0" earlier in another client's output is not a pass."""
        self.sign_in_git()
        self.start(client="codex")
        out = self.run_hook("post", client="codex", tool_name="Bash",
                            tool_input={"command": "cargo test -p studio"},
                            tool_response="setup exited with code 0\nError: database is locked")
        self.assertIn("[Lesson 9ca2cbbe", out["hookSpecificOutput"]["additionalContext"])

    def test_a_chained_retry_that_passes_counts_as_a_recovery(self):
        """Seen live: Claude applied the lesson as `make widget-cache && make widgets`."""
        self.sign_in_git()
        self.start()
        self.run_hook("post", hook_event_name="PostToolUseFailure", tool_name="Bash",
                      tool_input={"command": "cargo test -p studio"},
                      error="Exit code 101\nError: database is locked")
        self.run_hook("post", tool_name="Bash",
                      tool_input={"command": "cargo clean -p studio && cargo test -p studio"},
                      tool_response={"stdout": "test result: ok", "stderr": "", "interrupted": False})
        state = json.loads((self.repo / ".hamster-oss" / "lessons-injected.json").read_text())
        self.assertEqual(state["recoveries"], 1)
        self.assertEqual(state["pendingCommands"], {})

    def test_a_failure_piped_through_tail_or_head_still_fires(self):
        """Seen on Foundry on 12 Dec 2026: `cargo test ... | tail -30` exited 0, so Claude Code
        sent it to PostToolUse as a pass and no lesson fired."""
        self.sign_in_git()
        self.start()
        out = self.run_hook("post", hook_event_name="PostToolUse", tool_name="Bash",
                            tool_input={"command": "cargo test -p studio --lib | tail -20"},
                            tool_response={"stdout": "   Compiling studio\nerror: database is locked",
                                           "stderr": "", "interrupted": False})
        self.assertIn("[Lesson 9ca2cbbe", out["hookSpecificOutput"]["additionalContext"])
        # The same command passing through the pipe now counts as the recovery.
        self.run_hook("post", hook_event_name="PostToolUse", tool_name="Bash",
                      tool_input={"command": "cargo test -p studio --lib | tail -20"},
                      tool_response={"stdout": "test result: ok. 3 passed; 0 failed",
                                     "stderr": "", "interrupted": False})
        state = json.loads((self.repo / ".hamster-oss" / "lessons-injected.json").read_text())
        self.assertEqual(state["recoveries"], 1)

    def test_antigravity_piped_failure_fires_despite_exit_code_zero(self):
        self.sign_in_git()
        self.start(client="antigravity")
        payload = {
            "hookEventName": "PostToolUse", "error": "", "conversationId": "c1",
            "result": "Command exited with code 0.\n\nCommand output:\n"
                      "error: database is locked\r\n",
            "toolCall": {"args": {"CommandLine": "cargo test -p studio 2>&1 | head -40"},
                         "name": "run_command"},
        }
        self.assertEqual(self.run_hook("post", client="antigravity", **payload), {})
        staged = json.loads((self.repo / ".hamster-oss" / ".pending-nudge.json").read_text())
        self.assertIn("[Lesson 9ca2cbbe", json.dumps(staged))

    def test_cargo_test_cut_off_by_head_still_fires(self):
        """Edwin's review: `cargo test | head` can stop before `test result: FAILED.`."""
        self.sign_in_git()
        self.start()
        out = self.run_hook("post", hook_event_name="PostToolUse", tool_name="Bash",
                            tool_input={"command": "cd apps/studio && cargo test -p studio | head -5"},
                            tool_response={"stdout": "running 3 tests\ntest a ... ok\n"
                                                     "test sqlite::write ... FAILED\n"
                                                     "database is locked",
                                           "stderr": "", "interrupted": False})
        self.assertIn("[Lesson 9ca2cbbe", out["hookSpecificOutput"]["additionalContext"])

    def test_a_passing_or_unrelated_pipeline_does_not_fire(self):
        self.sign_in_git()
        self.start()
        for command, stdout in (
            # Passing: a summary that names failures is not a failure line.
            ("cargo test -p studio | tail -20", "test result: ok. 3 passed; 0 failed\n"
                                                "database is locked retried and passed"),
            # Failing lines from a command no lesson names: reading a log is not running it.
            ("cat build.log | tail -5", "error: database is locked"),
            ("grep -h error: notes.txt | head", "error: database is locked"),
            # `||` is not a pipe.
            ("cargo test -p studio || true", "error: database is locked"),
            # The pipe reads an old log; the earlier `cargo test` in the chain passed.
            ("cargo test -p studio && cat old.log | tail", "error: database is locked"),
        ):
            out = self.run_hook("post", hook_event_name="PostToolUse", tool_name="Bash",
                                tool_input={"command": command},
                                tool_response={"stdout": stdout, "stderr": "",
                                               "interrupted": False})
            self.assertIsNone(out, command)
        self.assertFalse(any(e["event"] == "fired" for e in self.log()))

    def test_a_repository_outside_our_git_is_not_asked_for(self):
        self.sign_in_git()
        sh(self.repo, "git", "remote", "set-url", "origin", "https://github.com/gethamster/oss-system")
        hooks.save_repositories(URL, {"provider": "github", "repositories": [
            {"fullName": "gethamster/oss-system", "provider": "github"}]}, self.home, NOW)
        self.start()
        self.assertEqual(self.requests, [])

class LessonTriggersTest(unittest.TestCase):
    """Local hooks cache `lesson-index` on read and inject <=2 lessons on failing commands
    or unseen code areas while deduplicating and tracking post-trigger recoveries."""

    def test_caches_index_matches_error_and_area_and_tracks_recovery(self):
        import lesson_triggers  # noqa: PLC0415

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            index_payload = {
                "tool_name": "mcp__foundry__read",
                "tool_input": {"path": "knowledge/lesson-index"},
                "tool_response": json.dumps({
                    "revision": "rev-1",
                    "count": 2,
                    "lessons": [
                        {
                            "id": "9ca2cbbe-0000-4000-8000-000000000001",
                            "shortId": "9ca2cbbe",
                            "path": "lessons/sqlite-lock.md",
                            "title": "SQLite writer queue returns database is locked",
                            "paths": ["apps/studio/server/src/knowledge_files"],
                            "errors": ["database is locked"],
                            "commands": ["cargo test"],
                            "fix": "Serialize SQLite writes through the single writer queue.",
                        },
                        {
                            "id": "af1fd001-0000-4000-8000-000000000002",
                            "shortId": "af1fd001",
                            "path": "lessons/kata-symlink.md",
                            "title": "Move to Kata refused with absolute symlink",
                            "paths": ["apps/agent/src"],
                            "errors": ["a path led outside of the filesystem"],
                            "commands": ["docker run"],
                            "fix": "Carry normalized absolute symlink targets as link text.",
                        },
                    ],
                }),
            }
            self.assertTrue(lesson_triggers.cache_index_from_tool(root, index_payload))
            self.assertTrue((root / ".hamster-oss/lesson-index.json").exists())

            # Failing command injects the matching lesson once.
            fail = {
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test -p studio"},
                "tool_response": {"exit_code": 101, "stderr": "Error: database is locked"},
            }
            hit = lesson_triggers.match_command(root, fail)
            self.assertIsNotNone(hit)
            self.assertIn("9ca2cbbe", hit)
            self.assertIn("database is locked", hit)
            # Duplicate failure does not inject the same lesson again.
            self.assertIsNone(lesson_triggers.match_command(root, fail))

            # Subsequent passing command records a post-trigger recovery.
            ok = {
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test -p studio"},
                "tool_response": {"exit_code": 0, "stdout": "test result: ok"},
            }
            self.assertIsNone(lesson_triggers.match_command(root, ok))
            state = json.loads((root / ".hamster-oss/lessons-injected.json").read_text())
            self.assertEqual(state["recoveries"], 1)

            # Entering a new code area injects the path-matched lesson once.
            area_hit = lesson_triggers.match_edit(root, [str(root / "apps/agent/src/coding.rs")])
            self.assertIsNotNone(area_hit)
            self.assertIn("af1fd001", area_hit)
            # Second edit in the same area stays quiet.
            self.assertIsNone(
                lesson_triggers.match_edit(root, [str(root / "apps/agent/src/delivery_run.rs")])
            )
            self.assertEqual(len(state["recoveredEvents"]), 1)
            self.assertEqual(
                state["recoveredEvents"][0]["lessonId"],
                "9ca2cbbe-0000-4000-8000-000000000001",
            )

    def test_capy_payloads_and_stale_guidance_refresh_nudge(self):
        import lesson_triggers  # noqa: PLC0415

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Guidance read when cache is missing nudges to read knowledge/lesson-index.
            guidance_read = {
                "tool": "mcp__foundry__read",
                "input": {"path": "threads/5b4c9a43-bc41-4e81-986c-91ece12f865b/guidance"},
                "summary": json.dumps({
                    "threadId": "5b4c9a43-bc41-4e81-986c-91ece12f865b",
                    "guidance": {"revision": "rev-1", "lessonIndexRevision": "rev-2"},
                }),
            }
            nudge = lesson_triggers.stale_index_nudge(root, guidance_read)
            self.assertIsNotNone(nudge)
            self.assertIn("read knowledge/lesson-index", nudge)

            # Caching lesson-index via Capy read payload at rev-2 silences the nudge.
            capy_index = {
                "tool": "mcp__foundry__read",
                "input": {"path": "knowledge/lesson-index"},
                "summary": json.dumps({
                    "revision": "rev-2",
                    "count": 1,
                    "lessons": [{
                        "id": "9ca2cbbe-0000-4000-8000-000000000001",
                        "shortId": "9ca2cbbe",
                        "path": "lessons/sqlite-lock.md",
                        "title": "SQLite writer queue returns database is locked",
                        "paths": ["apps/studio/server"],
                        "errors": ["database is locked"],
                        "commands": [],
                        "fix": "Serialize SQLite writes through the single writer queue.",
                    }],
                }),
            }
            self.assertTrue(lesson_triggers.cache_index_from_tool(root, capy_index))
            self.assertIsNone(lesson_triggers.stale_index_nudge(root, guidance_read))

            # Capy failing bash payload matches error and passing bash records recovery.
            capy_fail = {
                "tool": "bash",
                "input": {"command": "cargo test -p studio"},
                "isError": True,
                "exitCode": 101,
                "summary": "stderr: database is locked",
            }
            hit = lesson_triggers.match_command(root, capy_fail)
            self.assertIsNotNone(hit)
            self.assertIn("9ca2cbbe", hit)
            capy_ok = {
                "tool": "bash",
                "input": {"command": "cargo test -p studio"},
                "isError": False,
                "exitCode": 0,
                "summary": "ok",
            }
            self.assertIsNone(lesson_triggers.match_command(root, capy_ok))
            state = json.loads((root / ".hamster-oss/lessons-injected.json").read_text())
            self.assertEqual(state["recoveries"], 1)
            self.assertEqual(len(state["recoveredEvents"]), 1)

            # Commit nudge mentions create threads/<id>/lesson-uses when a thread is given.
            commit_msg = lesson_triggers.match_commit(
                root, thread="5b4c9a43-bc41-4e81-986c-91ece12f865b"
            )
            self.assertIn(
                "create threads/5b4c9a43-bc41-4e81-986c-91ece12f865b/lesson-uses",
                commit_msg or "",
            )

    def test_claude_failure_event_injects_and_marker_lets_passing_retry_count(self):
        import lesson_triggers  # noqa: PLC0415

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / ".hamster-oss").mkdir()
            (root / ".hamster-oss/lesson-index.json").write_text(json.dumps({"lessons": [{
                "id": "9ca2cbbe-0000-4000-8000-000000000001", "shortId": "9ca2cbbe",
                "path": "lessons/sqlite-lock.md", "title": "SQLite returns database is locked",
                "paths": [], "errors": ["database is locked"], "commands": [], "fix": "Retry."}]}))
            # Claude Code sends a failing command to PostToolUseFailure, output in `error`.
            failure = {"hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
                       "tool_input": {"command": "./check.sh"},
                       "error": "Exit code 1\nError: database is locked"}
            self.assertIn("9ca2cbbe", lesson_triggers.match_command(root, failure) or "")
            marker = root / ".hamster-oss/lessons-pending"
            self.assertTrue(marker.exists(), "the shell pre-filter needs the marker")
            # The passing retry arrives on PostToolUse; "0 failed" there is not a failure.
            passed = {"hook_event_name": "PostToolUse", "tool_name": "Bash",
                      "tool_input": {"command": "./check.sh"},
                      "tool_response": {"stdout": "3 passed; 0 failed", "stderr": ""}}
            self.assertIsNone(lesson_triggers.match_command(root, passed))
            state = json.loads((root / ".hamster-oss/lessons-injected.json").read_text())
            self.assertEqual(state["recoveries"], 1)
            self.assertFalse(marker.exists())

    def test_pipeline_head_and_failure_lines(self):
        import lesson_triggers as t  # noqa: PLC0415

        self.assertEqual(t._pipeline_head("cargo test -p studio | tail -20"), "cargo test -p studio")
        self.assertEqual(t._pipeline_head("make 2>&1 |& tee log | head"), "make 2>&1")
        self.assertEqual(t._pipeline_head("cd x && cargo test|tail"), "cargo test")
        # Only the command feeding the pipe: an earlier command in a chain is not its head.
        self.assertEqual(t._pipeline_head("cargo test && cat old.log | tail"), "cat old.log")
        self.assertEqual(t._pipeline_head("make || cargo test 2>&1 | head"), "cargo test 2>&1")
        self.assertEqual(t._pipeline_head("cd x; cargo test | head"), "cargo test")
        self.assertEqual(t._pipeline_head("cd x\ncargo test | head"), "cargo test")
        self.assertEqual(t._pipeline_head("echo 'a && b' | tail"), "echo 'a && b'")
        for plain in ("a || b", 'echo "x|y"', "echo 'a|b' && ls", "ls"):
            self.assertIsNone(t._pipeline_head(plain), plain)
        failing = ("error: could not compile", "error[E0425]: cannot find value",
                   "fatal: not a git repository", "thread 'main' panicked at src/x.rs",
                   "test result: FAILED. 1 passed; 2 failed", "FAILED tests/a.py::b",
                   "Traceback (most recent call last):", "npm ERR! code 1", "Exit code 2",
                   # `cargo test | head` cut off before the summary still shows the test.
                   "test prices::rounds_to_cents ... FAILED")
        for text in failing:
            self.assertIsNotNone(t._pipe_masked_head("x | tail", "ok\n" + text), text)
        passing = ("test result: ok. 3 passed; 0 failed", "warning: unused import",
                   "not found in cache, fetching", "0 errors", "exit code 0",
                   "Some tests failed earlier but were retried",
                   "test prices::rounds_to_cents ... ok", "test flaky ... FAILED earlier, retried")
        for text in passing:
            self.assertIsNone(t._pipe_masked_head("x | tail", text), text)
        # Claude Code's reply is a dict: its lines are read, not its JSON.
        reply = json.dumps({"stdout": "Compiling\nerror: boom", "stderr": ""})
        self.assertEqual(t._pipe_masked_head("cargo build | tail", reply), "cargo build")


def kit_module():
    import kit  # noqa: PLC0415

    return kit


if __name__ == "__main__":
    unittest.main()
