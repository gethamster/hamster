import unittest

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
