"""Install, remove and check the agent kit for one client (`hooks.py install|uninstall|doctor`).

Run from a built kit (`build_kit.py`), unpacked at `~/.hamster-oss/agent-kit/<version>/`:

- `install --client <client> --url <instance MCP address>` registers the kit for that
  instance; the bundle names none, so every instance serves the same bytes. Without `--url`
  it reuses the one instance this machine already knows, and refuses when it knows none or
  several. Then:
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
  (plugin.json, native TypeScript hooks.ts, and skills/hamster-oss), the same files as its
  public repository, for Capy's plugin_save. Neither names an instance: the person adds the
  instance's MCP server in Capy, and the hooks run the kit installed here.
- `install --client omp` copies the skill to `~/.omp/agent/skills/hamster-oss` and the kit's
  extension to `~/.omp/agent/extensions/hamster-oss.ts` (under `PI_CODING_AGENT_DIR` when
  set, as OMP does for a named profile). It touches no other OMP file.
- Saving repositories configures the Git credential helper only for instances with
  built-in repositories. An update also reconciles the cached list.
- `uninstall` reverses that for the client; when no client keeps the kit, it also revokes
  the Git token, forgets it and removes the helper from Git. `doctor` reports what is
  installed, the instances and repositories the hooks know, whether the current checkout is
  on, and the Git sign-in: helper configured, token present and live, `git ls-remote` works.
- `check` is the fast offline check: one row per client the kit ships, each with its
  installed version, where it lives and the exact next step. An unknown client is
  `unsupported` with the supported list.

Install and doctor say in plain words whether the hooks are active in the current checkout,
and when they are dormant, why and which clone would switch them on.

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
# Where the Capy plugin is published, for Capy's "add plugin from repository": the same
# files `build_kit.py --capy-plugin` writes, with no instance and no secret in them.
CAPY_PLUGIN_REPOSITORY = "https://github.com/gethamster/hamster-oss-capy-plugin"
MARKETPLACE = "hamster-oss"
MARK = ": hamster-oss-kit"
HOOKS_PY = "{{HOOKS_PY}}"


def _kit():
    """This kit's root and manifest; refuses the unbuilt source folder."""
    root = hooks.KIT_ROOT
    manifest = hooks._load_json(root / "manifest.json")
    if not manifest.get("version"):
        raise SystemExit(
            "This is the kit's source, not a built kit. Build one with "
            "build_kit.py --out <folder>, or fetch it from your Hamster instance "
            "(read agent-kit)."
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


# The clients the kit ships, by their `--client` name, in kit.json's order.
CLIENTS = ("claude", "codex", "cursor", "antigravity", "capy", "omp")


def supported():
    """The supported `--client` names, as people and `read agent-kit` name them."""
    return ["claude-code" if c == "claude" else c for c in CLIENTS]


def unsupported(client):
    names = ", ".join(supported())
    return {"ok": False, "client": client, "reason": "unsupported", "supported": supported(),
            "next": f"The agent kit has no client named {client!r}. Use one of: {names}. "
                    "Any other MCP client can still connect to the instance's MCP address "
                    "without the kit."}


def resolve_url(url, home):
    """The instance this install is for: `--url`, or the one instance already known.

    Returns (url, None) or (None, a refusal that says what to pass)."""
    known = sorted(hooks.load_instances(home))
    if url:
        found = hooks.mcp_url(url)
        if found:
            return found, None
        return None, {"ok": False, "reason": "bad_url",
                      "detail": f"{url} is not an instance MCP address.",
                      "next": "Pass --url https://<instance host>/mcp, the address the "
                              "connect page names."}
    if len(known) == 1:
        return known[0], None
    detail = ("This machine knows no Hamster instance yet." if not known else
              "This machine knows several Hamster instances: " + ", ".join(known) + ".")
    return None, {"ok": False, "reason": "url_required", "known": known, "detail": detail,
                  "next": "Run install again with --url <instance MCP address>, the "
                          "address of the instance you are connecting."}


def _register(url, home, version, client):
    path = hooks.instances_path(home)
    cache = hooks._load_json(path)
    entry = dict(cache.get(url) or {})
    entry.setdefault("name", hooks.instance_name(url))
    entry["kit"] = {**(entry.get("kit") or {}), "installed": version}
    hooks._write_json(path, {**cache, url: entry})
    hooks.register_client(url, client, home)
    installed_path = hooks.kit_home(home) / "installed.json"
    hooks._write_json(installed_path, {**hooks._load_json(installed_path), client: version})
    return url


def _unregister(home, client):
    """Forget that the kit is installed for `client` on each instance (instances stay)."""
    path = hooks.instances_path(home)
    cache = hooks._load_json(path)
    if not cache:
        return
    hooks._write_json(path, {
        url: ({**entry, "clients": [c for c in entry.get("clients") or [] if c != client]}
              if isinstance(entry, dict) else entry)
        for url, entry in cache.items()})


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
            "next": "Ask the person to start a new Codex session; the hook definitions didn't change." if same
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
    """The plugin folder for plugin_save: the same files as its public repository."""
    plugin = _capy_plugin(home)
    if plugin.exists() or plugin.is_symlink():
        shutil.rmtree(plugin) if plugin.is_dir() and not plugin.is_symlink() else plugin.unlink()
    plugin.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(active / "capy", plugin)
    return {
        "plugin": str(plugin),
        "skill": str(plugin / "skills" / PLUGIN),
        "hooks": str(plugin / "hooks.ts"),
        "repository": CAPY_PLUGIN_REPOSITORY,
        "next": (
            f"Ask the person to add the Hamster OSS plugin in any Capy thread from "
            f"{CAPY_PLUGIN_REPOSITORY} (or save {plugin} there with plugin_save), and approve "
            "its hooks for this device in Settings → Devices → Plugin hooks."
        ),
    }


def _capy_uninstall(home):
    plugin = _capy_plugin(home)
    if plugin.is_symlink() or plugin.is_file():
        plugin.unlink()
    elif plugin.is_dir():
        shutil.rmtree(plugin)
    return {"plugin": "removed", "path": str(plugin)}


def _omp_paths(home):
    """(skill folder, extension file) in OMP's agent folder."""
    agent = hooks.omp_home(home)
    return agent / "skills" / PLUGIN, agent / "extensions" / f"{PLUGIN}.ts"


def _omp_install(active, home):
    skill, extension = _omp_paths(home)
    _omp_uninstall(home)
    skill.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(active / "skills" / PLUGIN, skill)
    extension.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(active / "omp" / "hooks.ts", extension)
    return {"skill": str(skill), "hooks": str(extension),
            "next": "Ask the person to start a new OMP session, so the skill and hooks load."}


def _omp_uninstall(home):
    skill, extension = _omp_paths(home)
    if skill.is_symlink():
        skill.unlink()
    elif skill.is_dir():
        shutil.rmtree(skill)
    extension.unlink(missing_ok=True)
    return {"skill": "removed", "hooks": str(extension)}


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


def _origin(url):
    """The instance origin of an MCP address, or None."""
    origin = url[: -len("/mcp")] if url.endswith("/mcp") else url
    try:
        return git_credential.normal_origin(origin) if origin else None
    except git_credential.HelperError:
        return None


def sync_git(home, url):
    """Follow the saved providers, including repositories retained with repos --add."""
    entry = hooks.load_instances(home).get(url)
    if not hooks.repositories_saved(entry):
        return None
    active = hooks.kit_home(home) / "current"
    if not active.exists():
        return None
    origin = _origin(url)
    if not origin:
        return {"ok": False, "detail": f"{url} names no instance origin."}
    try:
        script = active / "scripts" / "hooks.py"
        if not hooks.has_builtin_git(entry):
            if not git_credential.unconfigure(origin, script)["removed"]:
                return {"ok": False, "detail": "Git could not remove the kit's sign-in helper. Check your Git settings."}
            return None
        done = git_credential.configure(origin, script)
    except git_credential.HelperError as error:
        return {"ok": False, "detail": str(error)}
    return {"ok": True, **done,
            "next": "The first git fetch, clone or push to this address opens the browser "
                    "once to approve Git access."}


def install(client, home, now, cwd=None, url=None):
    if client not in CLIENTS:
        return unsupported(client)
    root, manifest = _kit()
    url, refused = resolve_url(url, home)
    if refused:
        return {"client": client, "version": manifest["version"], **refused}
    active = _active(root, home)
    if client == "claude":
        result = _claude_install(active)
    elif client in ("cursor", "antigravity"):
        result = _file_install(client, active, home)
    elif client == "capy":
        result = _capy_install(active, home)
    elif client == "omp":
        result = _omp_install(active, home)
    else:
        result = _codex_install(active, home)
    if result.get("ok", True):
        _register(url, home, manifest["version"], client)
        git = sync_git(home, url)
    else:
        url, git = None, None
    out = {"client": client, "version": manifest["version"], "kit": str(active),
           "instance": url, "git": git, **result}
    here = checkout(cwd, home, client)
    return {**out, "here": here} if here else out


def uninstall(client, home, now, cwd=None, url=None):
    if client not in CLIENTS:
        return unsupported(client)
    if client == "claude":
        steps = [_run("claude", "plugin", "uninstall", f"{PLUGIN}@{MARKETPLACE}"),
                 _run("claude", "plugin", "marketplace", "remove", MARKETPLACE)]
        result = {"steps": steps}
    elif client in ("cursor", "antigravity"):
        result = _file_uninstall(client, home)
    elif client == "capy":
        result = _capy_uninstall(home)
    elif client == "omp":
        result = _omp_uninstall(home)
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
    _unregister(home, client)
    git = None if left else _git_uninstall(home)
    return {"client": client, "uninstalled": True, "git": git, **result}


def _git_origins(home, url=None, *, builtin_only=True):
    """Limit checks to Built-in Git unless cleaning up an older installation."""
    target = hooks.mcp_url(url) if url else None
    return sorted(origin for known, entry in hooks.load_instances(home).items()
                  if (not target or known == target)
                  and (not builtin_only or hooks.has_builtin_git(entry))
                  and (origin := _origin(known)))


def _git_uninstall(home):
    """The last client is gone: revoke and forget each Git token, and remove the helper."""
    out = []
    # Older kits installed the helper for every instance, even before the first sync.
    for origin in _git_origins(home, builtin_only=False):
        logout = git_credential.logout(origin)
        script = hooks.kit_home(home) / "current" / "scripts" / "hooks.py"
        out.append({**logout, **git_credential.unconfigure(origin, script)})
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
        }
    if client == "omp":
        skill, extension = _omp_paths(home)
        return {"skill": (skill / "SKILL.md").is_file(), "hooks": extension.is_file()}
    config = hooks._load_json(_codex_home(home) / "hooks.json")
    commands = [h.get("command", "") for groups in (config.get("hooks") or {}).values()
                for g in groups or [] for h in g.get("hooks") or []]
    return {"skill": (_codex_skill(home) / "SKILL.md").is_file(),
            "hooks": sum(MARK in c for c in commands)}


def _location(client, home):
    """Where a client's part of the kit lives on this machine."""
    if client == "claude":
        return f"Claude Code plugin {PLUGIN}@{MARKETPLACE}"
    if client in ("cursor", "antigravity"):
        skill, path, _ = _file_client(client, home)
        return f"{skill} and {path}"
    if client == "capy":
        return str(_capy_plugin(home))
    if client == "omp":
        return " and ".join(map(str, _omp_paths(home)))
    return f"{_codex_skill(home)} and {_codex_home(home) / 'hooks.json'}"


def _install_command(client, url):
    name = "claude-code" if client == "claude" else client
    target = f" --url {url}" if url else " --url <instance MCP address>"
    return f"python3 {hooks.KIT_ROOT / 'scripts' / 'hooks.py'} install --client {name}{target}"


def _rows(home, current_version, url):
    """One row per client the kit ships: installed version, location and the next step."""
    installed = hooks.installed_clients(home)
    rows = []
    for client in CLIENTS:
        have = installed.get(client) or None
        label = hooks.client_label(client)
        if not have:
            state = "not_installed"
            step = (f"Not set up for {label}. To set it up, run "
                    f"`{_install_command(client, url)}` from the downloaded kit.")
        elif current_version and have != current_version:
            state = "outdated"
            step = (f"{label} has kit {have}; this machine's kit is {current_version}. "
                    f"Run `{_install_command(client, url)}` from the new kit.")
        else:
            state = "installed"
            step = ""
        rows.append({"client": "claude-code" if client == "claude" else client,
                     "label": label, "state": state, "installedVersion": have,
                     "location": _location(client, home), "next": step})
    return rows


def check(client, home, now=None, cwd=None, url=None, expected_version=None):
    """Fast, offline-only check reading local installed.json and instances.json only.

    Never runs subprocesses, git ls-remote, or network probes. `reason` is for the named
    client; `clients` has one row per client the kit ships.
    """
    if client not in CLIENTS:
        return unsupported(client)
    base = hooks.kit_home(home)
    current = base / "current"
    manifest = hooks._load_json(current / "manifest.json") if current.exists() else {}
    current_version = manifest.get("version") or None
    installed = hooks.installed_clients(home)
    installed_version = installed.get(client) or None
    target_version = expected_version or current_version
    norm = hooks.mcp_url(url) if url else None

    def result(ok, reason, next_step=""):
        return {"ok": ok, "client": client, "version": target_version,
                "installedVersion": installed_version, "reason": reason,
                "next": next_step, "clients": _rows(home, current_version, norm)}

    label = hooks.client_label(client)
    if not current.exists() or (not installed and not current_version):
        name = "claude-code" if client == "claude" else client
        return {**result(False, "missing_kit",
                         "The agent kit is not installed on this machine. Follow the install "
                         f"steps of read agent-kit?client={name}."), "installedVersion": None}
    if not installed_version:
        return result(False, "missing_client",
                      f"The kit is on this machine but not set up for {label}. Run "
                      f"`{_install_command(client, norm)}`.")
    if (expected_version and installed_version != expected_version) or (
        current_version and installed_version != current_version
    ):
        return result(False, "outdated",
                      f"{label} has kit {installed_version}; the instance serves "
                      f"{target_version}. Follow the update steps.")
    instances = hooks.load_instances(home)
    if norm:
        entry = instances.get(norm)
        if entry is None:
            return result(False, "missing_instance",
                          f"The kit is set up, but not for {norm}. Run "
                          f"`{_install_command(client, norm)}` and save its repository list.")
        if not hooks.repositories_saved(entry):
            return result(False, "missing_repos",
                          "Save the instance's repository list: read source, then pass it "
                          f"to `hooks.py repos --url {norm}`.")
    elif not instances:
        return result(False, "missing_instance",
                      f"No instance is registered. Run `{_install_command(client, None)}`.")
    return result(True, "ok")


def _activation_urls(home):
    """{instance: [clone URLs]} that would switch the hooks on in a checkout."""
    out = {}
    for url, entry in hooks.load_instances(home).items():
        urls = []
        for repo in entry.get("repositories") or []:
            if not isinstance(repo, dict) or not repo.get("fullName"):
                continue
            provider = str(repo.get("provider") or "").lower()
            if repo.get("cloneUrl") or repo.get("remote"):
                urls.append(repo.get("cloneUrl") or repo["remote"])
            elif provider == "github":
                urls.append(f"https://{repo.get('host') or 'github.com'}/{repo['fullName']}")
            elif repo.get("host"):
                urls.append(f"https://{repo['host']}/{repo['fullName']}")
        out[url] = urls
    return out


def checkout(cwd, home, client):
    """Whether the hooks speak in the checkout at `cwd`, and why, in plain words."""
    root = hooks.repo_root(cwd or Path.cwd())
    if root is None:
        return {"repository": None, "hooks": "dormant", "why": "not_a_checkout",
                "summary": "This folder is not a Git checkout. The hooks work only inside a "
                           "checkout of one of your project's repositories."}
    on, url, why = hooks.switched_on(root, home)
    remotes = sorted({f"{host}/{path}" for host, path in hooks.remotes(root)})
    activation = _activation_urls(home)
    report = {"repository": str(root), "remotes": remotes, "instance": url, "why": why}
    if why == "off":
        return {**report, "hooks": "off",
                "summary": "The hooks are off in this checkout because it has a "
                           ".hamster-oss/off file. Delete that file to turn them on."}
    if on:
        server = hooks.find_instance(client, root, home, url)
        where = (f"its remote is a repository of {hooks.instance_name(url)}'s project"
                 if why == "project" else "it has a .hamster-oss/on file")
        connected = ("" if server else
                     f" This {hooks.client_label(client)} has no MCP server for the instance "
                     "yet, so the hooks only suggest connecting it.")
        return {**report, "hooks": "active", "mcpServer": server[0] if server else None,
                "summary": f"The hooks are active in this checkout: {where}.{connected}"}
    clone_urls = sorted({u for urls in activation.values() for u in urls})
    report = {**report, "hooks": "dormant", "activateWith": clone_urls}
    if not activation:
        return {**report, "summary": "The hooks are dormant here: no Hamster instance is "
                                     "registered on this machine yet. Run the kit's install "
                                     "with --url <instance MCP address>."}
    if not clone_urls:
        names = ", ".join(sorted(activation))
        return {**report, "summary": "The hooks are dormant here: no repository list is "
                                     f"saved yet for {names}. Read source and save it with "
                                     "hooks.py repos --url <instance MCP address>; then a "
                                     "checkout of one of those repositories switches them on."}
    seen = ", ".join(remotes) if remotes else "no Git remote"
    return {**report, "summary": f"The hooks are dormant here: this checkout's remotes "
                                 f"({seen}) are not one of your project's repositories. Work "
                                 f"in a clone of {clone_urls[0]}"
                                 + (f" (or {len(clone_urls) - 1} more)" if len(clone_urls) > 1 else "")
                                 + " to switch them on, or add a .hamster-oss/on file here."}


def doctor(client, home, now, cwd=None, url=None):
    if client not in CLIENTS:
        return unsupported(client)
    base = hooks.kit_home(home)
    current = base / "current"
    manifest = hooks._load_json(current / "manifest.json") if current.exists() else {}
    instances = []
    for known, entry in hooks.load_instances(home).items():
        instances.append({
            "url": known,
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
        "clients": _rows(home, manifest.get("version"),
                         hooks.mcp_url(url) if url else None),
    }
    here = checkout(cwd, home, client)
    report["here"] = {**here, "on": here["hooks"] == "active"}
    report["git"] = [git_check(origin, home) for origin in _git_origins(home, url)]
    report["ok"] = bool(report["installed"] and all(report["client_setup"].values())
                        and instances and all(g["helper"] for g in report["git"]))
    return report


def _clone_urls(home, origin):
    base = git_credential.git_base(origin) + "/"
    return [r["cloneUrl"] for entry in hooks.load_instances(home).values()
            for r in entry.get("repositories") or []
            if isinstance(r, dict) and r.get("provider") == "our_git"
            and str(r.get("cloneUrl") or "").startswith(base)]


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
