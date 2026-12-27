import unittest
import hashlib
import tempfile
from datetime import datetime, timezone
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


NOW = datetime(2026, 12, 1, 9, 30, tzinfo=timezone.utc)
NUMBERED = ["0001_baseline.sql", "0233_last.sql"]


class TimestampRules(unittest.TestCase):
    """The fresh history: new migrations are named by UTC time."""

    def check(self, current, added, merged=(1, 233)):
        return migrations.problems_for(current, {n: "A" for n in added}, list(merged), timestamps=True, now=NOW)[0]

    def test_timestamped_migration_passes_after_numbered_ones(self):
        name = "20261201093000_add_x.sql"
        self.assertEqual(self.check(NUMBERED + [name], [name]), [])
        self.assertGreater(migrations.version(name), 233)

    def test_new_hand_numbered_migration_is_refused(self):
        problems = self.check(NUMBERED + ["0234_add_x.sql"], ["0234_add_x.sql"])
        self.assertTrue(any("numbered by hand" in p and "migrations.py new" in p for p in problems), problems)

    def test_merged_numbered_migrations_still_pass(self):
        self.assertEqual(self.check(NUMBERED + ["0234_landed_first.sql"], [], merged=(1, 233, 234)), [])

    def test_duplicate_timestamp_versions_fail(self):
        names = ["20261201093000_a.sql", "20261201093000_b.sql"]
        problems = self.check(NUMBERED + names, names)
        self.assertTrue(any("version 20261201093000 is used by" in p for p in problems), problems)

    def test_timestamp_must_be_a_real_time_and_not_in_the_future(self):
        for name in ("20261341093000_bad_month.sql", "20271201093000_next_year.sql"):
            problems = self.check(NUMBERED + [name], [name])
            self.assertTrue(any(name in p and "migrations.py new" in p for p in problems), problems)

    def test_malformed_names_are_refused(self):
        for name in ("2026120109300_short.sql", "20261201093000_Bad-Name.sql"):
            problems = self.check(NUMBERED + [name], [name])
            self.assertTrue(any("YYYYMMDDHHMMSS_snake_case" in p for p in problems), problems)

    def test_late_merged_timestamp_warns_but_passes(self):
        late = "20261130120000_late.sql"
        merged = [1, 233, 20261201080000]
        self.assertEqual(self.check(NUMBERED + ["20261201080000_merged.sql", late], [late], merged), [])
        warnings = migrations.late_warnings([late], merged)
        self.assertEqual(len(warnings), 1)
        self.assertIn("20261201080000", warnings[0])
        self.assertIn("migrations.py new", warnings[0])
        self.assertEqual(migrations.late_warnings(["20261201090000_on_time.sql"], merged), [])

    def test_snapshot_applies_in_version_order(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("20261201093000_b.sql", "0233_last.sql", "0001_baseline.sql"):
                (root / name).write_text("")
            self.assertEqual([p.name for p in migrations.ordered(root)],
                             ["0001_baseline.sql", "0233_last.sql", "20261201093000_b.sql"])


class NewMigration(unittest.TestCase):
    def test_new_writes_a_timestamped_file_the_guard_accepts(self):
        with tempfile.TemporaryDirectory() as temporary, \
             patch.object(migrations, "MIGRATIONS", Path(temporary)), patch("builtins.print"):
            path = migrations.create(SimpleNamespace(name="Add widget-index"), now=NOW)
            self.assertEqual(path.name, "20261201093000_add_widget_index.sql")
            self.assertEqual(TimestampRules().check(NUMBERED + [path.name], [path.name]), [])
            with self.assertRaises(SystemExit), patch("sys.stderr"):
                migrations.create(SimpleNamespace(name="other"), now=NOW)
            with self.assertRaises(SystemExit), patch("sys.stderr"):
                migrations.create(SimpleNamespace(name="1 bad!"), now=NOW)



class RollbackSafetyTest(unittest.TestCase):
    HISTORY = migrations.studio_rollback.statements(
        "CREATE TABLE chat_decisions (id uuid PRIMARY KEY, "
        "suggested_mode text CHECK (suggested_mode IN ('reply', 'react', 'stay_silent')));"
        "ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check "
        "CHECK (kind IN ('auto', 'manual'));"
    )

    def test_additive_allowlist_passes(self):
        sql = "\n".join([
            "CREATE TABLE offers (id uuid PRIMARY KEY);",
            "CREATE TABLE IF NOT EXISTS offer_notes (id uuid PRIMARY KEY);",
            "CREATE INDEX offers_id_idx ON offers (id);",
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS offers_uniq_idx ON offers (id);",
            "CREATE TYPE offer_state AS ENUM ('open', 'closed');",
            "CREATE SEQUENCE offer_seq;",
            "ALTER TYPE offer_state ADD VALUE IF NOT EXISTS 'expired';",
            "COMMENT ON TABLE offers IS 'Track offers';",
            "INSERT INTO offers (id) VALUES ('00000000-0000-0000-0000-000000000000');",
            "ALTER TABLE chat_decisions ADD COLUMN note text;",
            "ALTER TABLE chat_decisions ADD COLUMN IF NOT EXISTS retries integer NOT NULL DEFAULT 0;",
            "ALTER TABLE chat_decisions ADD COLUMN a text, ADD COLUMN b boolean NOT NULL DEFAULT false;",
        ])
        self.assertEqual(migrations.rollback_problems({"20261204000000_additive.sql": sql}, self.HISTORY), [])

    def test_non_additive_statements_fail(self):
        cases = [
            ("drop_column", "ALTER TABLE chat_decisions DROP COLUMN suggested_mode;"),
            ("drop_index", "DROP INDEX offers_id_idx;"),
            ("drop_index_concurrently", "DROP INDEX CONCURRENTLY IF EXISTS offers_id_idx;"),
            ("drop_table", "DROP TABLE chat_decisions;"),
            ("rename_column", "ALTER TABLE chat_decisions RENAME COLUMN suggested_mode TO mode;"),
            ("add_not_null_without_default", "ALTER TABLE chat_decisions ADD COLUMN req text NOT NULL;"),
            ("set_not_null", "ALTER TABLE chat_decisions ALTER COLUMN suggested_mode SET NOT NULL;"),
            ("add_primary_key", "ALTER TABLE chat_decisions ADD PRIMARY KEY (id);"),
            ("update", "UPDATE chat_decisions SET suggested_mode = 'reply';"),
            ("do_block", "DO $$ BEGIN PERFORM 1; END $$;"),
            ("create_function", "CREATE OR REPLACE FUNCTION f() RETURNS void LANGUAGE sql AS $$ SELECT 1; $$;"),
        ]
        for label, sql in cases:
            with self.subTest(label=label):
                problems = migrations.rollback_problems({"20261204000000_bad.sql": sql}, self.HISTORY)
                self.assertEqual(len(problems), 2, problems)  # the statement, then how to fix it
                self.assertIn("not rollback-safe", problems[0])

    def test_statement_splitting_handles_quotes_dollar_quotes_and_comments(self):
        sql = (
            "-- leading ; comment\n"
            "INSERT INTO offers (note) VALUES ('a;b');\n"
            "INSERT INTO offers (note) VALUES ('it''s;still;one');\n"
            "/* block ; comment */\n"
            'COMMENT ON COLUMN offers."col;name" IS \'ok;yes\';\n'
            "DO $$ BEGIN PERFORM 'a;b'; END $$;\n"
            "DO $tag$ BEGIN PERFORM 1; END $tag$;\n"
        )
        stmts = migrations.studio_rollback.statements(sql)
        self.assertEqual(len(stmts), 5, stmts)
        self.assertEqual(stmts[0], "INSERT INTO offers (note) VALUES ('a;b')")
        self.assertEqual(stmts[1], "INSERT INTO offers (note) VALUES ('it''s;still;one')")
        self.assertEqual(stmts[2], 'COMMENT ON COLUMN offers."col;name" IS \'ok;yes\'')
        self.assertEqual(stmts[3], "DO $$ BEGIN PERFORM 'a;b'; END $$")
        self.assertEqual(stmts[4], "DO $tag$ BEGIN PERFORM 1; END $tag$")

    def test_check_constraint_widening_and_rejection(self):
        # Superset against inline CREATE TABLE check (with NOT VALID).
        inline_widen = (
            "ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_suggested_mode_check;\n"
            "ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_suggested_mode_check "
            "CHECK (suggested_mode IN ('reply', 'react', 'stay_silent', 'offer_thread')) NOT VALID;"
        )
        self.assertEqual(migrations.rollback_problems({"20261204000000_widen_inline.sql": inline_widen}, self.HISTORY), [])

        # Superset against prior named ADD CONSTRAINT (without NOT VALID).
        named_widen = (
            "ALTER TABLE chat_decisions DROP CONSTRAINT IF EXISTS chat_decisions_kind_check;\n"
            "ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check "
            "CHECK (kind IN ('auto', 'manual', 'hybrid'));"
        )
        self.assertEqual(migrations.rollback_problems({"20261204000000_widen_named.sql": named_widen}, self.HISTORY), [])

        # Narrowed value set fails.
        narrowed = (
            "ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_suggested_mode_check;\n"
            "ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_suggested_mode_check "
            "CHECK (suggested_mode IN ('reply', 'react'));"
        )
        self.assertTrue(migrations.rollback_problems({"20261204000000_narrow.sql": narrowed}, self.HISTORY))

        # Mismatched column name fails.
        wrong_col = (
            "ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_suggested_mode_check;\n"
            "ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_suggested_mode_check "
            "CHECK (other_col IN ('reply', 'react', 'stay_silent', 'offer_thread'));"
        )
        self.assertTrue(migrations.rollback_problems({"20261204000000_wrong_col.sql": wrong_col}, self.HISTORY))

    def test_named_check_may_add_only_a_complete_alternative(self):
        add = "ALTER TABLE bindings ADD CONSTRAINT enabled CHECK"
        drop = "ALTER TABLE bindings DROP CONSTRAINT enabled"
        old = "state <> 'active' OR owner='service'"
        extra = "COALESCE((owner='platform' AND binding->>'kind'='hosted'), false)"
        history = [f"{add}({old}) NOT VALID"]

        def problems(expression):
            sql = f"{drop}; {add}({expression}) NOT VALID;"
            return migrations.rollback_problems({"20261206000000_binding.sql": sql}, history)

        self.assertEqual(problems(f"{old} OR {extra}"), [])
        for rejected in (f"{old} AND {extra}", f"owner='service' OR {extra}",
                         f"{old} OR {extra}) , DROP COLUMN state, ADD CHECK (true",
                         f"{old} OR {extra} AND state='active'", f"{old} OR arbitrary()"):
            self.assertTrue(problems(rejected), rejected)

    def test_marker_does_not_pass_a_refused_migration(self):
        # The release build refuses these whatever the comment says, so the guard must too.
        cases = {
            "drop_index": "-- no-transaction\n-- not rollback-safe: no Studio reads it\n"
                          "DROP INDEX CONCURRENTLY IF EXISTS offers_id_idx;",
            "update": "-- not rollback-safe: backfill\nALTER TABLE chat_decisions ADD COLUMN note text;\n"
                      "UPDATE chat_decisions SET note = '' WHERE note IS NULL;",
        }
        for label, sql in cases.items():
            with self.subTest(label=label):
                problems = migrations.rollback_problems({f"20261210000000_{label}.sql": sql}, self.HISTORY)
                self.assertEqual(len(problems), 2, problems)
                self.assertIn("not recognised as additive", problems[0])
                self.assertIn("idempotent application code", problems[1])

    def test_plain_add_column_passes(self):
        sql = "-- Add a note.\nALTER TABLE chat_decisions ADD COLUMN note text;"
        self.assertEqual(migrations.rollback_problems({"20261210000000_note.sql": sql}, self.HISTORY), [])

    def test_exempt_migrations_pass_by_name_only(self):
        for name in migrations.ROLLBACK_EXEMPT:
            sql = (migrations.MIGRATIONS / name).read_text()
            with self.subTest(name=name):
                self.assertEqual(migrations.rollback_problems({name: sql}, self.HISTORY), [])
                self.assertTrue(migrations.rollback_problems({"20261210000000_copy.sql": sql}, self.HISTORY))

    def test_committed_rollback_verdicts_since_20261204(self):
        # The released Slack repair moved open questions to a replacement install.
        # Existing databases pin its SQLx checksum. Require the original refusal
        # as well, so exempting it in the guard or rewriting it both fail here.
        repair = "20261215193542_chat_prompts_follow_app_update.sql"
        checksum = hashlib.sha384((migrations.MIGRATIONS / repair).read_bytes()).hexdigest()
        self.assertEqual(checksum, "a34ad8088e2fb8619299a481a1275b6178ca116c2e2e4f5d"
                                   "367201b7a0e533c4eb004c2d60e8ca43e1047e2bae517508")
        history = []
        checked = 0
        for path in migrations.ordered(migrations.MIGRATIONS):
            sql = path.read_text()
            if path.name >= "20261204":
                problems = migrations.rollback_problems({path.name: sql}, history)
                if path.name == repair:
                    self.assertTrue(any(repair in line and "not rollback-safe" in line for line in problems), problems)
                else:
                    self.assertEqual(problems, [], f"Unexpected rollback verdict for {path.name}")
                checked += 1
            history.extend(migrations.studio_rollback.statements(sql))
        self.assertGreater(checked, 0)

if __name__ == "__main__":
    unittest.main()
