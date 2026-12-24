-- When the sandbox owner last said that a thread's environment waits for a free machine, and
-- what waits: `new` (it holds no files yet), `kept` (the sandbox with the thread's files) or
-- `move` (the new sandbox of a move). The owner repeats it about once a minute, so an old time
-- means that it no longer waits (`team_work::machine_wait`). NULL while nothing waits.
--
-- Two columns without a default change the catalog only and rewrite no row.
ALTER TABLE team_delivery_environments
    ADD COLUMN machine_wait_at timestamptz,
    ADD COLUMN machine_wait_kind text;
