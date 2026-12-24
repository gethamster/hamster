-- What the sandbox of a recovered generation holds of the thread's files, as the sandbox owner
-- reported it: `kept` (the same sandbox), `copied` (a move copied them), `fresh` (the sandbox
-- started empty) or `unknown`. The agent is told exactly that (`team_work::recovery::Files`).
-- NULL for a recovery from before this column: only a restart in place is then known to have
-- kept its files.
--
-- A column without a default changes the catalog only and rewrites no row.
ALTER TABLE team_delivery_recoveries ADD COLUMN files text;
