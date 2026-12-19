-- What a teammate message asks for. 'message' is a plain message, as every earlier one was.
-- 'access:approve' and 'access:git_merge' ask for that access in the message's project: a
-- reply does not handle it, granting the access does. The kind is a label only, never body text.
-- Studio writes only those three values. A constant default needs no table rewrite.
ALTER TABLE team_messages ADD COLUMN IF NOT EXISTS kind text DEFAULT 'message' NOT NULL;
