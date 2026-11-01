import unittest
import hashlib
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import migrations


class GuardRules(unittest.TestCase):
    def check(self, current, changes=None, merged=None):
        return migrations.problems_for(current, changes or {}, merged or [])[0]

    def test_additive_migration_passes(self):
        self.assertEqual(self.check(["0001_baseline.sql", "0002_add_x.sql"], {"0002_add_x.sql": "A"}, [1]), [])

    def test_merged_migration_is_frozen(self):
        for status in ("M", "D"):
            problems = self.check(["0001_baseline.sql"], {"0001_baseline.sql": status}, [1])
            self.assertTrue(any("frozen" in p for p in problems), problems)

    def test_duplicate_versions_fail(self):
        problems = self.check(["0002_a.sql", "0002_b.sql"], {"0002_a.sql": "A", "0002_b.sql": "A"}, [1])
        self.assertTrue(any("version 0002" in p for p in problems), problems)

    def test_only_verified_historical_revisions_are_allowed(self):
        names = ["0001_baseline.sql", "0002_add_x.sql"]
        changes = {name: "M" for name in names}
        problems, added = migrations.problems_for(names, changes, [1, 2], {"0001_baseline.sql"})
        self.assertEqual(added, [])
        self.assertEqual(len(problems), 1)
        self.assertIn("0002_add_x.sql", problems[0])

    def test_source_revision_requires_both_reviewed_checksums(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            history = root / "migrations"
            history.mkdir()
            source = history / "0001_baseline.sql"
            source.write_bytes(b"revised")
            revisions = root / "migration_revisions.csv"
            revisions.write_text("path,previous_sha384,current_sha384\n"
                                 "migrations/0001_baseline.sql," + hashlib.sha384(b"original").hexdigest()
                                 + "," + hashlib.sha384(b"revised").hexdigest() + "\n")
            with patch.object(migrations, "REVISIONS", revisions), \
                 patch.object(migrations, "git", side_effect=lambda *args: "base" if args[0] == "merge-base" else str(root)), \
                 patch.object(migrations.subprocess, "run", return_value=SimpleNamespace(stdout=b"original")) as command:
                self.assertEqual(migrations.verified_rewrites("main", history, {source.name: "M"}), {source.name})
                source.write_bytes(b"unreviewed")
                self.assertEqual(migrations.verified_rewrites("main", history, {source.name: "M"}), set())
                source.write_bytes(b"revised")
                command.return_value = SimpleNamespace(stdout=b"different baseline")
                self.assertEqual(migrations.verified_rewrites("main", history, {source.name: "M"}), set())

    def test_versions_must_follow_the_base(self):
        problems = self.check(["0001_baseline.sql", "0003_x.sql", "0002_late.sql"],
                              {"0002_late.sql": "A"}, [1, 3])
        self.assertTrue(any("above 0003" in p for p in problems), problems)

    def test_names_are_checked(self):
        problems = self.check(["2_Bad-Name.sql"], {"2_Bad-Name.sql": "A"})
        self.assertTrue(any("NNNN_snake_case" in p for p in problems), problems)

    def test_normalize_drops_volatile_lines(self):
        dump = "\\restrict abc\n-- Dumped from database version 17.6\nCREATE TABLE t ();\n\n\n\n\\unrestrict abc\n"
        self.assertEqual(migrations.normalize(dump), "CREATE TABLE t ();\n")


if __name__ == "__main__":
    unittest.main()
