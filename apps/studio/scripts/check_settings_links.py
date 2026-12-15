#!/usr/bin/env python3
"""Verify that Settings hash links and labels match SettingsPanel.tsx and settings-route.ts."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
SETTINGS_PANEL_REL = Path("apps/studio/web/src/SettingsPanel.tsx")
SETTINGS_ROUTE_REL = Path("apps/studio/web/src/settings-route.ts")

SCAN_ROOTS = (
    Path("apps/studio/server/src"),
    Path("apps/studio/web/src"),
    Path("apps/studio/docs"),
    Path("apps/agent"),
)

EXCLUDED_FILES = {
    Path("apps/studio/web/src/settings-route.ts"),
    Path("apps/studio/web/src/SettingsPanel.tsx"),
    Path("apps/studio/web/src/managed-releases.ts"),
}
EXCLUDED_DIRS = (
    Path("apps/studio/web/src/flows"),
)
SKIP_DIR_NAMES = {
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
}
SKIP_SUFFIXES = {
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".ico",
    ".pdf",
    ".woff",
    ".woff2",
    ".ttf",
    ".eot",
    ".zip",
    ".gz",
    ".tar",
    ".mp4",
    ".webm",
    ".bin",
}

SETTINGS_HASH_RE = re.compile(r"#settings/([^\s\"'`<>)?#&,;\\|]+)")
DEPRECATED_LABEL_RE = re.compile(
    r"\bSettings\s*(?:→|->|\s>)\s*(?:Providers|Integrations|Models|GitHub|Identity)\b",
    re.IGNORECASE,
)
ROUTE_PROJECT_RE = re.compile(
    r"#settings\\/projects\\/[^\s]+?\\/\(([a-z0-9|-]+)\)"
)


def extract_panel_pages(panel_text: str) -> tuple[set[str], set[str]]:
    """Return (canonical_top, canonical_project) extracted from SettingsPanel.tsx."""
    groups: dict[str, set[str]] = {}
    for name in ("personalPages", "organizationPages", "instancePages", "projectPages"):
        block_match = re.search(
            rf"const\s+{name}\s*:\s*SettingsNavItem\[\]\s*=\s*\[(.*?)\];",
            panel_text,
            re.DOTALL,
        )
        if not block_match:
            raise ValueError(f"Could not find `{name}` array in {SETTINGS_PANEL_REL}")
        ids = set(re.findall(r"""\bid\s*:\s*["']([a-z0-9-]+)["']""", block_match.group(1)))
        if not ids:
            raise ValueError(f"Extracted 0 page IDs from `{name}` in {SETTINGS_PANEL_REL}")
        groups[name] = ids

    delivery_match = re.search(
        r"const\s+deliverySections\s*:\s*[^=]+=\s*\[(.*?)\];",
        panel_text,
        re.DOTALL,
    )
    delivery_values = (
        set(re.findall(r"""\bvalue\s*:\s*["']([a-z0-9-]+)["']""", delivery_match.group(1)))
        if delivery_match
        else set()
    )
    canonical_top = (
        groups["personalPages"] | groups["organizationPages"] | groups["instancePages"]
    )
    canonical_project = groups["projectPages"] | delivery_values
    return canonical_top, canonical_project


def extract_route_project_pages(route_text: str) -> set[str]:
    """Extract project-scoped page IDs from settings-route.ts regexes and verify consistency."""
    matches = ROUTE_PROJECT_RE.findall(route_text)
    if not matches:
        raise ValueError(
            f"Could not find `#settings/projects/.../(...)` regex in {SETTINGS_ROUTE_REL}"
        )
    parsed_sets = [set(m.split("|")) for m in matches]
    first = parsed_sets[0]
    if not first or any(not item for item in first):
        raise ValueError(f"Extracted 0 project page IDs from {SETTINGS_ROUTE_REL}")
    for other in parsed_sets[1:]:
        if other != first:
            raise ValueError(
                f"Inconsistent project page regexes in {SETTINGS_ROUTE_REL}: "
                f"{sorted(first)} vs {sorted(other)}"
            )
    return first


def load_canonical_pages(root: Path) -> tuple[set[str], set[str]]:
    panel_path = root / SETTINGS_PANEL_REL
    route_path = root / SETTINGS_ROUTE_REL
    canonical_top, canonical_project = extract_panel_pages(
        panel_path.read_text(encoding="utf-8")
    )
    route_project = extract_route_project_pages(route_path.read_text(encoding="utf-8"))
    if canonical_project != route_project:
        only_panel = sorted(canonical_project - route_project)
        only_route = sorted(route_project - canonical_project)
        raise ValueError(
            f"Project settings pages drifted between {SETTINGS_PANEL_REL} and {SETTINGS_ROUTE_REL}: "
            f"only in SettingsPanel.tsx={only_panel}, only in settings-route.ts={only_route}"
        )
    return canonical_top, canonical_project


def is_placeholder(segment: str) -> bool:
    if not segment:
        return True
    if any(ch in segment for ch in ("{", "}", "<", ">", "$", "[", "]", "*", "%")):
        return True
    if segment.startswith(".") or segment in ("...", "page", "id"):
        return True
    return False


def scan_text(
    rel_path: str,
    text: str,
    canonical_top: set[str],
    canonical_project: set[str],
) -> list[str]:
    findings: list[str] = []
    for lineno, line in enumerate(text.splitlines(), start=1):
        for match in SETTINGS_HASH_RE.finditer(line):
            raw = match.group(1).rstrip(".:")
            if not raw:
                continue
            if raw == "projects":
                continue
            if raw.startswith("projects/"):
                parts = raw.split("/")
                if len(parts) >= 3:
                    page = parts[2]
                    if not is_placeholder(page) and page not in canonical_project:
                        findings.append(
                            f"{rel_path}:{lineno}: unknown project settings page `#settings/projects/.../{page}` "
                            f"(allowed: {', '.join(sorted(canonical_project))})"
                        )
                continue
            page = raw.split("/")[0]
            if not is_placeholder(page) and page not in canonical_top:
                findings.append(
                    f"{rel_path}:{lineno}: unknown settings page `#settings/{page}` "
                    f"(not a canonical page in {SETTINGS_PANEL_REL})"
                )

        for match in DEPRECATED_LABEL_RE.finditer(line):
            findings.append(
                f"{rel_path}:{lineno}: deprecated settings label `{match.group(0)}`"
            )
    return findings


def is_excluded(rel_path: Path) -> bool:
    if rel_path in EXCLUDED_FILES:
        return True
    for excluded_dir in EXCLUDED_DIRS:
        if rel_path == excluded_dir or excluded_dir in rel_path.parents:
            return True
    return False


def scan_repo(root: Path) -> list[str]:
    canonical_top, canonical_project = load_canonical_pages(root)
    findings: list[str] = []
    for scan_root in SCAN_ROOTS:
        base = root / scan_root
        if not base.exists():
            continue
        for path in sorted(base.rglob("*")):
            if not path.is_file():
                continue
            if any(part in SKIP_DIR_NAMES for part in path.parts):
                continue
            if path.suffix.lower() in SKIP_SUFFIXES:
                continue
            rel = path.relative_to(root)
            if is_excluded(rel):
                continue
            try:
                text = path.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            findings.extend(scan_text(rel.as_posix(), text, canonical_top, canonical_project))
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=REPO_ROOT,
        help="Repository root directory (defaults to this checkout)",
    )
    args = parser.parse_args(argv)
    try:
        findings = scan_repo(args.root)
    except Exception as exc:
        print(f"check_settings_links: ERROR: {exc}", file=sys.stderr)
        return 2
    if findings:
        for finding in findings:
            print(finding, file=sys.stderr)
        print(
            f"check_settings_links: found {len(findings)} stale settings link/label issue(s).",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
