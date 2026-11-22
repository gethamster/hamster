-- Start work on the incident hand-off: with it on, the Discovery worker starts work on an
-- incident's issue thread when Chief's analysis suggests work. Off for every existing
-- hand-off; a constant default adds the column without rewriting the table.
ALTER TABLE signals_discovery_settings ADD COLUMN start_work boolean NOT NULL DEFAULT false;
