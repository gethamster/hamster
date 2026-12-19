-- What a teammate message asks for. 'message' is a plain message, as every earlier one was.
-- 'access:approve' and 'access:git_merge' ask for that access in the message's project: a
-- reply does not handle it, granting the access does. The kind is a label only, never body text.
-- A constant default needs no table rewrite. Every existing row takes 'message', so the check
-- is added NOT VALID and holds for them.
ALTER TABLE team_messages ADD COLUMN IF NOT EXISTS kind text DEFAULT 'message' NOT NULL;
ALTER TABLE team_messages ADD CONSTRAINT team_messages_kind_check
  CHECK (kind IN ('message','access:approve','access:git_merge')) NOT VALID;
