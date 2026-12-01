-- Record Jev routing decisions for Slack DM teammate-message replies (direct reply vs Chief).
-- Every existing row has kind in ('ambient_engagement', 'addressee'), so the new check is added
-- NOT VALID and needs no table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_kind_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check
    CHECK (kind IN ('ambient_engagement', 'addressee', 'message_reply')) NOT VALID;
