"""Install, remove and check the agent kit for one client (`hooks.py install|uninstall|doctor`).

Run from a built kit (`build_kit.py`), unpacked at `~/.hamster-oss/agent-kit/<version>/`:

- `install --client claude` points `current` at this kit, adds its folder as the
  `hamster-oss` Claude Code plugin marketplace and installs the `hamster-oss` plugin
  (the skill and its hooks), or updates both when they are already there.
- `install --client codex` points `current` at this kit, copies the skill to
  `~/.agents/skills/hamster-oss` and merges the four hooks into `~/.codex/hooks.json`,
  replacing earlier kit hooks and leaving the person's own hooks alone.
- `install --client cursor` copies the skill to `~/.cursor/skills/hamster-oss` and merges the
  kit's hooks (session start, pre-edit gate, stop) into `~/.cursor/hooks.json`.
- `install --client antigravity` copies the skill to `~/.gemini/config/skills/hamster-oss`
  and adds the kit's five hooks to `~/.gemini/config/hooks.json`.
- `install --client capy` writes the Capy plugin folder to `~/.capy/plugins/hamster-oss`
  (plugin.json, mcp.json, native TypeScript hooks.ts, and skills/hamster-oss).
- Every client also points Git at the kit's credential helper for the instance's Git address only
  (`credential.<origin>/git.helper`), so the first fetch, clone or push signs Git in once in
  the browser (git_credential.py).
- `uninstall` reverses that for the client; when no client keeps the kit, it also revokes
  the Git token, forgets it and removes the helper from Git. `doctor` reports what is
  installed, the instances and repositories the hooks know, whether the current checkout is
  on, and the Git sign-in: helper configured, token present and live, `git ls-remote` works.

Every command prints one JSON result. Standard library only.
"""

import json
import os
import shutil
import subprocess
from pathlib import Path

import git_credential
import hooks

PLUGIN = "hamster-oss"
MARKETPLACE = "hamster-oss"
MARK = ": hamster-oss-kit"
HOOKS_PY = "{{HOOKS_PY}}"


def _kit():
    """This kit's root and manifest; refuses the unbuilt source folder."""
    root = hooks.KIT_ROOT
    manifest = hooks._load_json(root / "manifest.json")
    if not (root / "instance.json").is_file() or not manifest.get("version"):
        raise SystemExit(
            "This is the kit's source, not a built kit. Build one with "
            "build_kit.py --mcp-url <instance MCP address> --out <folder>, or fetch it "
            "from your Hamster instance (read agent-kit)."
        )
    return root, manifest


def _active(root, home):
    """Point `current` at this kit when it is unpacked under the kit home."""
    base = hooks.kit_home(home)
    if root.parent != base.resolve() and root.parent != base:
        return root
    current = base / "current"
    before = current.resolve().name if current.is_symlink() else None
    previous = base / "previous"
    if before == root.name:
        # Another client already moved `current` here: keep what it kept.
        before = previous.read_text().strip() if previous.is_file() else None
    elif before:
        previous.write_text(before + "\n")
    _prune(base, keep={root.name, before})
    if current.is_symlink() or current.exists():
        if current.is_symlink() or current.is_file():
            current.unlink()
        else:
            shutil.rmtree(current)
    current.symlink_to(root.name)
    return current


def _prune(base, keep):
    """Remove kit versions other than this one and the one before it."""
    for path in base.iterdir():
        if path.is_dir() and not path.is_symlink() and path.name not in keep \
                and (path / "manifest.json").is_file():
            shutil.rmtree(path, ignore_errors=True)


def _register(root, home, version, client, now=None):
    own = hooks._load_json(root / "instance.json")
    url = hooks.normal_url(own.get("mcpUrl") or "")
    path = hooks.instances_path(home)
    cache = hooks._load_json(path)
    entry = dict(cache.get(url) or {})
    entry.setdefault("name", own.get("name") or hooks.instance_name(url))
    entry["kit"] = {**(entry.get("kit") or {}), "installed": version}
    hooks._write_json(path, {**cache, url: entry})
    if isinstance(own.get("repositories"), list) and own["repositories"] and not entry.get("repositories"):
        hooks.save_repositories(
            url,
            {"provider": own.get("provider"), "repositories": own["repositories"]},
            home,
            now or hooks.dt.datetime.now(hooks.dt.timezone.utc),
        )
    installed_path = hooks.kit_home(home) / "installed.json"
    hooks._write_json(installed_path, {**hooks._load_json(installed_path), client: version})
    return url


def _run(*args, max_output=800):
    try:
        done = subprocess.run(list(args), capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.SubprocessError) as error:
        return {"command": " ".join(args), "ok": False, "output": str(error)}
    output = (done.stdout + done.stderr).strip()
    if max_output is not None:
        output = output[-max_output:]
    return {"command": " ".join(args), "ok": done.returncode == 0, "output": output}


def _codex_home(home):
    return Path(os.environ.get("CODEX_HOME") or Path(home) / ".codex")


def _codex_skill(home):
    return Path(home) / ".agents" / "skills" / PLUGIN


def _without_kit_hooks(config):
    """The Codex hooks config with every kit hook group removed."""
    events = dict(config.get("hooks") or {})
    for event, groups in list(events.items()):
        kept = [g for g in groups or []
                if not any(MARK in str(h.get("command", "")) for h in g.get("hooks") or [])]
        if kept:
            events[event] = kept
        else:
            events.pop(event)
    return {**config, "hooks": events}


def _codex_install(active, home):
    skill = _codex_skill(home)
    if skill.exists() or skill.is_symlink():
        shutil.rmtree(skill) if skill.is_dir() and not skill.is_symlink() else skill.unlink()
    skill.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(active / "skills" / PLUGIN, skill)
    template = (active / "codex" / "hooks.json").read_text()
    script = json.dumps(str(active / "scripts" / "hooks.py"))[1:-1]
    ours = json.loads(template.replace(HOOKS_PY, script))
    path = _codex_home(home) / "hooks.json"
    before = hooks._load_json(path)
    config = _without_kit_hooks(before)
    events = dict(config["hooks"])
    for event, groups in ours["hooks"].items():
        events[event] = list(events.get(event) or []) + groups
    written = {**config, "hooks": events}
    hooks._write_json(path, written)
    # Codex keeps a hook approved while its command stays the same; ours names `current`.
    same = before.get("hooks") == written["hooks"]
    return {"skill": str(skill), "hooks": str(path),
            "next": "Ask the person to start a new Codex session; the hooks stay approved." if same
            else "Ask the person to approve the four Hamster OSS hooks in /hooks in Codex."}


# Clients whose hooks are one JSON file the kit merges into (Cursor, Antigravity):
# client -> (skill folder, hooks file, template in the kit).
def _file_client(client, home):
    home = Path(home)
    if client == "cursor":
        return (home / ".cursor" / "skills" / PLUGIN, home / ".cursor" / "hooks.json",
                "cursor/hooks.json")
    return (home / ".gemini" / "config" / "skills" / PLUGIN,
            home / ".gemini" / "config" / "hooks.json", "antigravity/hooks.json")


def _without_file_kit_hooks(client, config):
    """The Cursor or Antigravity hooks config with the kit's hooks removed."""
    if client == "antigravity":
        return {k: v for k, v in config.items() if MARK not in json.dumps(v)}
    events = dict(config.get("hooks") or {})
    for event, entries in list(events.items()):
        kept = [e for e in entries or [] if MARK not in str(e.get("command", ""))]
        if kept:
            events[event] = kept
        else:
            events.pop(event)
    return {"version": config.get("version", 1), **config, "hooks": events}


def _file_install(client, active, home):
    skill, path, template = _file_client(client, home)
    if skill.exists() or skill.is_symlink():
        shutil.rmtree(skill) if skill.is_dir() and not skill.is_symlink() else skill.unlink()
    skill.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(active / "skills" / PLUGIN, skill)
    script = json.dumps(str(active / "scripts" / "hooks.py"))[1:-1]
    ours = json.loads((active / template).read_text().replace(HOOKS_PY, script))
    config = _without_file_kit_hooks(client, hooks._load_json(path))
    if client == "antigravity":
        written = {**config, **ours}
    else:
        events = dict(config["hooks"])
        for event, entries in ours["hooks"].items():
            events[event] = list(events.get(event) or []) + entries
        written = {**config, "hooks": events}
    path.parent.mkdir(parents=True, exist_ok=True)
    hooks._write_json(path, written)
    label = hooks.client_label(client)
    return {"skill": str(skill), "hooks": str(path),
            "next": f"Ask the person to start a new {label} session, so the hooks load."}


def _file_uninstall(client, home):
    skill, path, _ = _file_client(client, home)
    if skill.is_dir():
        shutil.rmtree(skill)
    if path.is_file():
        hooks._write_json(path, _without_file_kit_hooks(client, hooks._load_json(path)))
    return {"skill": "removed", "hooks": str(path)}


def _capy_plugin(home):
    return Path(home) / ".capy" / "plugins" / PLUGIN


def _capy_install(active, home):
    plugin = _capy_plugin(home)
    if plugin.exists() or plugin.is_symlink():
        shutil.rmtree(plugin) if plugin.is_dir() and not plugin.is_symlink() else plugin.unlink()
    plugin.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(active / "capy", plugin)
    hooks_ts = plugin / "hooks.ts"
    script = json.dumps(str(active / "scripts" / "hooks.py"))[1:-1]
    hooks_ts.write_text(hooks_ts.read_text().replace(HOOKS_PY, script))
    return {
        "plugin": str(plugin),
        "skill": str(plugin / "skills" / PLUGIN),
        "hooks": str(hooks_ts),
        "mcp": str(plugin / "mcp.json"),
        "next": (
            f"Ask the person to save {plugin} in a Capy thread (with plugin_save), click "
            "Add plugin on the review link, connect the MCP server, and approve its hooks "
            "for this device in Settings → Devices → Plugin hooks."
        ),
    }


def _capy_uninstall(home):
    plugin = _capy_plugin(home)
    if plugin.is_symlink() or plugin.is_file():
        plugin.unlink()
    elif plugin.is_dir():
        shutil.rmtree(plugin)
    return {"plugin": "removed", "path": str(plugin)}


def _claude_install(active):
    listed = _run("claude", "plugin", "marketplace", "list", max_output=None)
    steps = []
    if MARKETPLACE in listed.get("output", ""):
        steps.append(_run("claude", "plugin", "marketplace", "update", MARKETPLACE))
    else:
        steps.append(_run("claude", "plugin", "marketplace", "add", str(active / "claude")))
    plugins = _run("claude", "plugin", "list", max_output=None)
    verb = "update" if f"{PLUGIN}@{MARKETPLACE}" in plugins.get("output", "") else "install"
    steps.append(_run("claude", "plugin", verb, f"{PLUGIN}@{MARKETPLACE}"))
    return {"steps": steps, "ok": all(s["ok"] for s in steps),
            "next": "Restart Claude Code (or start a new session) to load the plugin."}


def _origin(root):
    """The kit's instance origin, or None for a kit without one."""
    origin = hooks._load_json(root / "instance.json").get("origin")
    try:
        return git_credential.normal_origin(origin) if origin else None
    except git_credential.HelperError:
        return None


def _git_install(active, root):
    origin = _origin(root)
    if not origin:
        return {"ok": False, "detail": "The kit names no instance origin."}
    try:
        done = git_credential.configure(origin, active / "scripts" / "hooks.py")
    except git_credential.HelperError as error:
        return {"ok": False, "detail": str(error)}
    return {"ok": True, **done,
            "next": "The first git fetch, clone or push to this address opens the browser "
                    "once to approve Git access."}


def install(client, home, now, cwd=None):
    root, manifest = _kit()
    active = _active(root, home)
    if client == "claude":
        result = _claude_install(active)
    elif client in ("cursor", "antigravity"):
        result = _file_install(client, active, home)
    elif client == "capy":
        result = _capy_install(active, home)
    else:
        result = _codex_install(active, home)
    if result.get("ok", True):
        url = _register(root, home, manifest["version"], client, now)
        git = _git_install(active, root)
    else:
        url, git = None, None
    return {"client": client, "version": manifest["version"], "kit": str(active),
            "instance": url, "git": git, **result}


def uninstall(client, home, now, cwd=None):
    if client == "claude":
        steps = [_run("claude", "plugin", "uninstall", f"{PLUGIN}@{MARKETPLACE}"),
                 _run("claude", "plugin", "marketplace", "remove", MARKETPLACE)]
        result = {"steps": steps}
    elif client in ("cursor", "antigravity"):
        result = _file_uninstall(client, home)
    elif client == "capy":
        result = _capy_uninstall(home)
    else:
        skill = _codex_skill(home)
        if skill.is_dir():
            shutil.rmtree(skill)
        path = _codex_home(home) / "hooks.json"
        if path.is_file():
            hooks._write_json(path, _without_kit_hooks(hooks._load_json(path)))
        result = {"skill": "removed", "hooks": str(path)}
    installed_path = hooks.kit_home(home) / "installed.json"
    left = {k: v for k, v in hooks._load_json(installed_path).items() if k != client}
    hooks._write_json(installed_path, left)
    git = None if left else _git_uninstall(home)
    return {"client": client, "uninstalled": True, "git": git, **result}


def _git_origins(home):
    """Every instance origin the kit knows, from its MCP addresses."""
    origins = set()
    for url in hooks.load_instances(home):
        with_mcp = url[: -len("/mcp")] if url.endswith("/mcp") else url
        try:
            origins.add(git_credential.normal_origin(with_mcp))
        except git_credential.HelperError:
            continue
    return sorted(origins)


def _git_uninstall(home):
    """The last client is gone: revoke and forget each Git token, and remove the helper."""
    out = []
    for origin in _git_origins(home):
        logout = git_credential.logout(origin)
        out.append({**logout, **git_credential.unconfigure(origin)})
    return out


def _client_check(client, home):
    if client == "claude":
        listed = _run("claude", "plugin", "list", max_output=None)
        return {"plugin": f"{PLUGIN}@{MARKETPLACE}" in listed.get("output", "")}
    if client in ("cursor", "antigravity"):
        skill, path, _ = _file_client(client, home)
        return {"skill": (skill / "SKILL.md").is_file(),
                "hooks": json.dumps(hooks._load_json(path)).count(MARK)}
    if client == "capy":
        plugin = _capy_plugin(home)
        hooks_ts = plugin / "hooks.ts"
        has_hooks = hooks_ts.is_file() and "hamster-oss-kit" in hooks_ts.read_text(errors="replace")
        return {
            "plugin": (plugin / "plugin.json").is_file(),
            "skill": (plugin / "skills" / PLUGIN / "SKILL.md").is_file(),
            "hooks": has_hooks,
            "mcp": (plugin / "mcp.json").is_file(),
        }
    config = hooks._load_json(_codex_home(home) / "hooks.json")
    commands = [h.get("command", "") for groups in (config.get("hooks") or {}).values()
                for g in groups or [] for h in g.get("hooks") or []]
    return {"skill": (_codex_skill(home) / "SKILL.md").is_file(),
            "hooks": sum(MARK in c for c in commands)}


def check(client, home, now=None, cwd=None, url=None, expected_version=None):
    """Fast, offline-only check reading local installed.json and instances.json only.

    Never runs subprocesses, git ls-remote, or network probes.
    """
    base = hooks.kit_home(home)
    current = base / "current"
    manifest = hooks._load_json(current / "manifest.json") if current.exists() else {}
    current_version = manifest.get("version") or None
    installed = hooks.installed_clients(home)
    installed_version = installed.get(client) or None
    target_version = expected_version or current_version
    if not current.exists() or (not installed and not current_version):
        return {
            "ok": False,
            "version": target_version,
            "installedVersion": None,
            "reason": "missing_kit",
        }
    if not installed_version:
        return {
            "ok": False,
            "version": target_version,
            "installedVersion": None,
            "reason": "missing_client",
        }
    if (expected_version and installed_version != expected_version) or (
        current_version and installed_version != current_version
    ):
        return {
            "ok": False,
            "version": target_version,
            "installedVersion": installed_version,
            "reason": "outdated",
        }
    instances = hooks.load_instances(home)
    if url:
        entry = instances.get(hooks.normal_url(url))
        if entry is None:
            return {
                "ok": False,
                "version": target_version,
                "installedVersion": installed_version,
                "reason": "missing_instance",
            }
        if not hooks.repositories_saved(entry):
            return {
                "ok": False,
                "version": target_version,
                "installedVersion": installed_version,
                "reason": "missing_repos",
            }
    elif not instances:
        return {
            "ok": False,
            "version": target_version,
            "installedVersion": installed_version,
            "reason": "missing_instance",
        }
    return {
        "ok": True,
        "version": target_version,
        "installedVersion": installed_version,
        "reason": "ok",
    }


def doctor(client, home, now, cwd=None):
    base = hooks.kit_home(home)
    current = base / "current"
    manifest = hooks._load_json(current / "manifest.json") if current.exists() else {}
    instances = []
    for url, entry in hooks.load_instances(home).items():
        instances.append({
            "url": url,
            "repositories": len(entry.get("repositories") or []),
            # Where each repository is cloned and pushed.
            "cloneUrls": [r["cloneUrl"] for r in entry.get("repositories") or []
                          if isinstance(r, dict) and r.get("cloneUrl")],
            "refreshedAt": entry.get("refreshedAt"),
            "repositoriesStale": hooks.repositories_stale(entry, now),
        })
    report = {
        "client": client,
        "kit": {"current": str(current) if current.exists() else None,
                "version": manifest.get("version")},
        "installed": hooks.installed_clients(home).get(client),
        "client_setup": _client_check(client, home),
        "instances": instances,
    }
    root = hooks.repo_root(cwd or Path.cwd())
    if root is not None:
        on, url, why = hooks.switched_on(root, home)
        server = hooks.find_instance(client, root, home, url) if on else None
        report["here"] = {"repository": str(root), "on": on, "why": why, "instance": url,
                          "mcpServer": server[0] if server else None}
    report["git"] = [git_check(origin, home) for origin in _git_origins(home)]
    report["ok"] = bool(report["installed"] and all(report["client_setup"].values())
                        and instances and all(g["helper"] for g in report["git"]))
    return report


def _clone_urls(home, origin):
    base = git_credential.git_base(origin) + "/"
    return [r["cloneUrl"] for entry in hooks.load_instances(home).values()
            for r in entry.get("repositories") or []
            if isinstance(r, dict) and str(r.get("cloneUrl") or "").startswith(base)]


def git_check(origin, home, ls_remote=git_credential.ls_remote, check=git_credential.probe):
    """The Git sign-in for one instance: helper configured, token present and live, and a dry
    `git ls-remote` of one of its repositories. Never opens the browser and never pushes."""
    helpers = git_credential.configured(origin)
    ours = bool(helpers) and helpers[0] == "" and any(
        "git-credential" in h and origin in h for h in helpers)
    report = {"origin": origin, "gitAddress": git_credential.git_base(origin), "helper": ours,
              **git_credential.status(origin)}
    clone_urls = _clone_urls(home, origin)
    if not ours:
        return {**report, "state": "not_configured",
                "next": "Run the kit's install again: Git does not use its helper for this address."}
    if clone_urls and report["token"] and not report.get("expired"):
        listed = ls_remote(clone_urls[0])
        report["lsRemote"] = {"url": clone_urls[0], **listed}
        if not git_credential.status(origin)["token"]:
            report.update(token=False, state="revoked",
                          next="Your Hamster instance no longer accepts this machine's Git token (revoked). "
                               "The next git fetch, clone or push opens the browser to approve again.")
            return report
        if listed["ok"]:
            record = git_credential.token_store().get(origin)
            pushed = check(clone_urls[0], record["token"], "/info/refs?service=git-receive-pack") \
                if record else None
            report["canPush"] = {200: True, 403: False}.get(pushed)
            report["state"] = "ok"
            report["next"] = ("You can read here but not push: ask a project admin for Write Git."
                              if pushed == 403 else
                              "Git access expires within 3 days; the browser asks again then."
                              if report.get("expiresSoon") else "")
            return report
        return {**report, "state": "ls_remote_failed",
                "next": "git ls-remote failed with the stored token: " + listed["detail"]}
    if report["token"] and report.get("expired"):
        return {**report, "state": "expired",
                "next": "Git access expired. The next git fetch, clone or push opens the browser "
                        "to approve again."}
    if not report["token"]:
        return {**report, "state": "not_signed_in",
                "next": "The next git fetch, clone or push to this address opens the browser "
                        "once to approve Git access."}
    return {**report, "state": "signed_in",
            "next": "Save the repository list (read source) so doctor can test a clone address."}
