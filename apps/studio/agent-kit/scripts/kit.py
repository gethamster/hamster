"""Install, remove and check the agent kit for one client (`hooks.py install|uninstall|doctor`).

Run from a built kit (`build_kit.py`), unpacked at `~/.hamster-oss/agent-kit/<version>/`:

- `install --client claude` points `current` at this kit, adds its folder as the
  `hamster-oss` Claude Code plugin marketplace and installs the `hamster-oss` plugin
  (the skill and both hooks), or updates both when they are already there.
- `install --client codex` points `current` at this kit, copies the skill to
  `~/.agents/skills/hamster-oss` and merges the two hooks into `~/.codex/hooks.json`,
  replacing earlier kit hooks and leaving the person's own hooks alone.
- `uninstall` reverses that for the client; `doctor` reports what is installed, the
  instances and repositories the hooks know, and whether the current checkout is on.

Every command prints one JSON result. Standard library only.
"""

import json
import os
import shutil
import subprocess
from pathlib import Path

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


def _register(root, home, version, client):
    own = hooks._load_json(root / "instance.json")
    url = hooks.normal_url(own.get("mcpUrl") or "")
    path = hooks.instances_path(home)
    cache = hooks._load_json(path)
    entry = dict(cache.get(url) or {})
    entry.setdefault("name", own.get("name") or hooks.instance_name(url))
    entry["kit"] = {**(entry.get("kit") or {}), "installed": version}
    hooks._write_json(path, {**cache, url: entry})
    installed_path = hooks.kit_home(home) / "installed.json"
    hooks._write_json(installed_path, {**hooks._load_json(installed_path), client: version})
    return url


def _run(*args):
    try:
        done = subprocess.run(list(args), capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.SubprocessError) as error:
        return {"command": " ".join(args), "ok": False, "output": str(error)}
    output = (done.stdout + done.stderr).strip()
    return {"command": " ".join(args), "ok": done.returncode == 0, "output": output[-800:]}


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
            else "Ask the person to approve the two Hamster OSS hooks in /hooks in Codex."}


def _claude_install(active):
    listed = _run("claude", "plugin", "marketplace", "list")
    steps = []
    if MARKETPLACE in listed.get("output", ""):
        steps.append(_run("claude", "plugin", "marketplace", "update", MARKETPLACE))
    else:
        steps.append(_run("claude", "plugin", "marketplace", "add", str(active / "claude")))
    plugins = _run("claude", "plugin", "list")
    verb = "update" if f"{PLUGIN}@{MARKETPLACE}" in plugins.get("output", "") else "install"
    steps.append(_run("claude", "plugin", verb, f"{PLUGIN}@{MARKETPLACE}"))
    return {"steps": steps, "ok": all(s["ok"] for s in steps),
            "next": "Restart Claude Code (or start a new session) to load the plugin."}


def install(client, home, now, cwd=None):
    root, manifest = _kit()
    active = _active(root, home)
    result = (_claude_install(active) if client == "claude" else _codex_install(active, home))
    if result.get("ok", True):
        url = _register(root, home, manifest["version"], client)
    else:
        url = None
    return {"client": client, "version": manifest["version"], "kit": str(active),
            "instance": url, **result}


def uninstall(client, home, now, cwd=None):
    if client == "claude":
        steps = [_run("claude", "plugin", "uninstall", f"{PLUGIN}@{MARKETPLACE}"),
                 _run("claude", "plugin", "marketplace", "remove", MARKETPLACE)]
        result = {"steps": steps}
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
    return {"client": client, "uninstalled": True, **result}


def _client_check(client, home):
    if client == "claude":
        listed = _run("claude", "plugin", "list")
        return {"plugin": f"{PLUGIN}@{MARKETPLACE}" in listed.get("output", "")}
    config = hooks._load_json(_codex_home(home) / "hooks.json")
    commands = [h.get("command", "") for groups in (config.get("hooks") or {}).values()
                for g in groups or [] for h in g.get("hooks") or []]
    return {"skill": (_codex_skill(home) / "SKILL.md").is_file(),
            "hooks": sum(MARK in c for c in commands)}


def doctor(client, home, now, cwd=None):
    base = hooks.kit_home(home)
    current = base / "current"
    manifest = hooks._load_json(current / "manifest.json") if current.exists() else {}
    instances = []
    for url, entry in hooks.load_instances(home).items():
        instances.append({
            "url": url,
            "repositories": len(entry.get("repositories") or []),
            # Where each Our Git repository is cloned and pushed.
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
    report["ok"] = bool(report["installed"] and all(report["client_setup"].values())
                        and instances)
    return report
