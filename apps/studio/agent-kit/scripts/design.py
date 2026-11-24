"""Design-choice signals in a session's own changes (decision "design choices go up as
proposals, driven by the kit").

`signals(root, base)` compares the checkout's tracked files (committed or not) with `base`
using a few git calls and returns `{key: plain description}`, one entry per signal:

- `dependency:<manifest>:<name>`: a dependency added to a `package.json`, `Cargo.toml`,
  `pyproject.toml` or `go.mod` (a version bump of an existing one does not count).
- `migration:<path>`: a file added under a `migrations/` folder.
- `config:<path>`: an added `AGENTS.md`, `CLAUDE.md`, `components.json`, `.mcp.json` or
  hooks file.
- `mcp:<path>[:<heading>]`: a `## ` section added to an `ontology*.md`, or a file added
  under a `system_mcp/` or `mcp/` folder.
- `area:<dir>`: a file added in a top-level directory (or one directly under `apps/`,
  `packages/`, `crates/`, `services/`) that did not exist at `base`.
- `removed:<count>`: `REMOVED_FILES` or more files deleted (renames do not count).

Untracked files are left out, so screenshots and scratch files never count. Standard library
only, Python 3.9 or newer.
"""

import json
import re
import subprocess

REMOVED_FILES = 10
MANIFESTS = ("package.json", "Cargo.toml", "pyproject.toml", "go.mod")
CONFIG_NAMES = ("AGENTS.md", "CLAUDE.md", "components.json", ".mcp.json", "hooks.json")
CONFIG_PATHS = (".claude/settings.json", ".codex/hooks.json")
NESTED_ROOTS = ("apps", "packages", "crates", "services")
SKIP_AREAS = (".hamster-oss", ".supabuild")
NPM_SECTIONS = ("dependencies", "devDependencies", "peerDependencies", "optionalDependencies")


def git(root, *args):
    try:
        done = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True,
                              timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    return done.stdout if done.returncode == 0 else None


def changes(root, base):
    """[(status, path)] of tracked changes since `base`, renames as their new path."""
    out = git(root, "diff", "-M", "--name-status", base) or ""
    found = []
    for line in out.splitlines():
        parts = line.split("\t")
        if len(parts) >= 2:
            found.append((parts[0][:1], parts[-1]))
    return found


# ------------------------------------------------------------------ manifests


def npm_names(text):
    try:
        data = json.loads(text) if text.strip() else {}
    except ValueError:
        return set()
    if not isinstance(data, dict):
        return set()
    return {name for section in NPM_SECTIONS
            for name in (data.get(section) or {}) if isinstance(data.get(section), dict)}


def cargo_names(text):
    names, section = set(), ""
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        table = re.match(r"^\[([^\]]+)\]$", line)
        if table:
            section = table.group(1).strip()
            sub = re.match(r"^(?:.+\.)?(?:dev-|build-)?dependencies\.([A-Za-z0-9_-]+)$", section)
            if sub:
                names.add(sub.group(1))
            continue
        if re.search(r"(^|\.)(dev-|build-)?dependencies$", section):
            entry = re.match(r"^([A-Za-z0-9_-]+)\s*=", line)
            if entry:
                names.add(entry.group(1))
    return names


def pyproject_names(text):
    """PEP 621 `dependencies`, optional dependencies, dependency groups and Poetry's tables."""
    names, section, array = set(), "", None
    for line in text.splitlines():
        if array is not None:
            array += " " + line
            if "]" not in line:
                continue
            for item in re.findall(r"[\"']([A-Za-z0-9_.\-]+)", array):
                names.add(item.lower())
            array = None
            continue
        table = re.match(r"^\s*\[([^\]]+)\]\s*$", line)
        if table:
            section = table.group(1).strip()
            continue
        entry = re.match(r"^\s*([A-Za-z0-9_.\"-]+)\s*=\s*(.*)$", line)
        if not entry:
            continue
        key, value = entry.group(1).strip('"'), entry.group(2)
        listed = (section == "project" and key == "dependencies") or section in (
            "project.optional-dependencies", "dependency-groups")
        if listed and value.startswith("["):
            array = value
            if "]" in value:
                line, array = value, None
                for item in re.findall(r"[\"']([A-Za-z0-9_.\-]+)", line):
                    names.add(item.lower())
        elif "poetry" in section and section.endswith("dependencies") and key != "python":
            names.add(key.lower())
    return names


def gomod_names(text):
    names, block = set(), False
    for line in text.splitlines():
        line = line.split("//", 1)[0].strip()
        if line.startswith("require ("):
            block = True
            continue
        if block and line == ")":
            block = False
            continue
        single = re.match(r"^require\s+(\S+)\s+v\S+", line)
        if single:
            names.add(single.group(1))
        elif block and re.match(r"^\S+\s+v\S+", line):
            names.add(line.split()[0])
    return names


PARSERS = {"package.json": npm_names, "Cargo.toml": cargo_names,
           "pyproject.toml": pyproject_names, "go.mod": gomod_names}


def read_now(root, path):
    try:
        return (root / path).read_text(errors="replace")
    except OSError:
        return ""


def new_dependencies(root, base, path):
    parse = PARSERS[path.rsplit("/", 1)[-1]]
    before = parse(git(root, "show", f"{base}:{path}") or "")
    return sorted(parse(read_now(root, path)) - before)


# -------------------------------------------------------------------- signals


def existed(root, base, directory):
    return bool((git(root, "ls-tree", "-d", "--name-only", base, directory) or "").strip())


def area_of(path):
    parts = path.split("/")
    if len(parts) < 2 or parts[0] in SKIP_AREAS or parts[0].startswith("."):
        return None
    if parts[0] in NESTED_ROOTS and len(parts) >= 3:
        return f"{parts[0]}/{parts[1]}"
    return parts[0]


def ontology_sections(root, base, path):
    out = git(root, "diff", "-U0", base, "--", path) or ""
    return [line[1:].strip()[3:].strip() for line in out.splitlines()
            if line.startswith("+## ")]


def signals(root, base):
    """{key: description} of the design-choice signals since `base`."""
    found, removed, areas = {}, 0, {}
    for status, path in changes(root, base):
        name = path.rsplit("/", 1)[-1]
        if status == "D":
            removed += 1
            continue
        if name in MANIFESTS:
            for dep in new_dependencies(root, base, path):
                found[f"dependency:{path}:{dep}"] = f"new dependency {dep} in {path}"
        if name.endswith(".md") and name.startswith("ontology"):
            for heading in ontology_sections(root, base, path):
                found[f"mcp:{path}:{heading}"] = f"new ontology section '{heading}'"
        if status != "A":
            continue
        segments = path.split("/")
        if "migrations" in segments[:-1]:
            found[f"migration:{path}"] = f"new migration {path}"
        if name in CONFIG_NAMES or path in CONFIG_PATHS or path.endswith(CONFIG_PATHS):
            found[f"config:{path}"] = f"new config or agent-rule file {path}"
        if ("system_mcp" in segments[:-1] or "mcp" in segments[:-1]) and "." in name:
            found[f"mcp:{path}"] = f"new MCP route file {path}"
        area = area_of(path)
        if area and area not in areas:
            areas[area] = not existed(root, base, area)
        if area and areas[area]:
            found[f"area:{area}"] = f"new top-level area {area}/"
    if removed >= REMOVED_FILES:
        found[f"removed:{removed}"] = f"{removed} files removed"
    return found
