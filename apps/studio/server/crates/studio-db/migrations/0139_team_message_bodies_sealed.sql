-- Teammate message bodies are stored sealed: AES-256-GCM under a key Studio derives from its
-- service secret (`team_messages/seal.rs`), so the database alone does not show the words.
-- Expand step: new messages carry `body_sealed` and its `key_version`, with `body` NULL.
-- Messages from before keep their plain `body` until a later release removes them and the
-- `body` column.
-- An older Studio still running during the deploy keeps writing plain bodies, which this
-- release reads; only its read of a new sealed message fails until it is replaced.
-- squawk-ignore ban-drop-not-null
ALTER TABLE team_messages ALTER COLUMN body DROP NOT NULL;
ALTER TABLE team_messages ADD COLUMN body_sealed bytea;
ALTER TABLE team_messages ADD COLUMN key_version bigint;

-- Each message has its words in exactly one form, and a sealed body names its key.
-- Existing rows have only `body`, so the check holds for them; NOT VALID skips the table scan.
ALTER TABLE team_messages
    ADD CONSTRAINT team_messages_body_once
    CHECK ((body IS NULL) <> (body_sealed IS NULL) AND (body_sealed IS NULL) = (key_version IS NULL)) NOT VALID;
