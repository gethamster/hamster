import tempfile
import unittest
from pathlib import Path

import check_settings_links as checker


SAMPLE_PANEL = """
const personalPages: SettingsNavItem[] = [
  { id: "agents", label: "Agents", icon: Plug },
  { id: "personal-inference", label: "Inference", icon: Cpu },
  { id: "personal-source", label: "Source", icon: GitBranch },
];
const organizationPages: SettingsNavItem[] = [
  { id: "organization-agents", label: "Agents", icon: Plug },
  { id: "people", label: "People", icon: UserRound },
];
const projectPages: SettingsNavItem[] = [
  { id: "variables", label: "Variables and secrets", icon: LockKeyhole },
  { id: "source", label: "Source", icon: GitBranch },
  { id: "access", label: "Access", icon: LockKeyhole },
];
const instancePages: SettingsNavItem[] = [
  { id: "web-search", label: "Web search", icon: Radio },
  { id: "instance-source", label: "Source", icon: GitBranch },
];
"""

SAMPLE_ROUTE = r"""
export function settingsPageFromHash(hash = window.location.hash) {
  const project = /^#settings\/projects\/([^/]+)\/(source|variables|access)(?:\?.*)?$/.exec(hash);
  return project;
}
export function settingsProjectFromHash(hash = window.location.hash) {
  const match = /^#settings\/projects\/([^/]+)\/(source|variables|access)(?:\?.*)?$/.exec(hash);
  return match;
}
"""


class CheckSettingsLinksTest(unittest.TestCase):
    def test_extracts_canonical_pages_and_matches_route(self):
        top, project = checker.extract_panel_pages(SAMPLE_PANEL)
        self.assertEqual(
            top,
            {
                "agents",
                "personal-inference",
                "personal-source",
                "organization-agents",
                "people",
                "web-search",
                "instance-source",
            },
        )
        self.assertEqual(project, {"variables", "source", "access"})
        self.assertEqual(checker.extract_route_project_pages(SAMPLE_ROUTE), project)

    def test_fails_loudly_when_zero_ids_extracted(self):
        with self.assertRaises(ValueError):
            checker.extract_panel_pages("const personalPages = [];")
        with self.assertRaises(ValueError):
            checker.extract_route_project_pages("export function settingsPageFromHash() {}")

    def test_fails_loudly_when_panel_and_route_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / checker.SETTINGS_PANEL_REL).parent.mkdir(parents=True, exist_ok=True)
            (root / checker.SETTINGS_PANEL_REL).write_text(SAMPLE_PANEL, encoding="utf-8")
            drifted_route = SAMPLE_ROUTE.replace("source|variables|access", "source|variables")
            (root / checker.SETTINGS_ROUTE_REL).write_text(drifted_route, encoding="utf-8")
            with self.assertRaises(ValueError) as ctx:
                checker.load_canonical_pages(root)
            self.assertIn("drifted", str(ctx.exception))

    def test_scan_text_flags_stale_hashes_and_labels(self):
        top, project = checker.extract_panel_pages(SAMPLE_PANEL)
        sample = "\n".join(
            [
                "valid top: https://h.test/#settings/personal-inference",
                "valid bare: https://h.test/#settings",
                "valid project: https://h.test/#settings/projects/123/source",
                "valid placeholder top: https://h.test/#settings/<page> #settings/{page} #settings/${page}",
                "valid placeholder proj: #settings/projects/<id>/<page> #settings/projects/{p}/{page}",
                "valid rust generic: fn load() -> AppResult<Settings> { todo!() }",
                "stale top: https://h.test/#settings/providers.",
                "stale github: #settings/github",
                "stale integrations: #settings/integrations",
                "stale project: #settings/projects/123/nonexistent",
                "stale label arrow: Settings → Providers",
                "stale label ascii: Settings -> Integrations",
                "stale label gt: Settings > Models",
                "stale label github: Settings > GitHub",
                "stale label identity: Settings → Identity",
            ]
        )
        findings = checker.scan_text("sample.rs", sample, top, project)
        self.assertEqual(len(findings), 9, findings)
        joined = "\n".join(findings)
        for expected in (
            "#settings/providers",
            "#settings/github",
            "#settings/integrations",
            "#settings/projects/.../nonexistent",
            "Settings → Providers",
            "Settings -> Integrations",
            "Settings > Models",
            "Settings > GitHub",
            "Settings → Identity",
        ):
            self.assertIn(expected, joined)
        self.assertNotIn("AppResult<Settings>", joined)

    def test_live_repository_passes(self):
        self.assertEqual(checker.scan_repo(checker.REPO_ROOT), [])


if __name__ == "__main__":
    unittest.main()
