-- Per-channel cooldown between the bot's unprompted posts and reactions, set per organization
-- (features/slack-and-teams-team-bots.md, section 3.4). No row means the default of 30 minutes;
-- 0 turns the cooldown off. A burst skipped for it is recorded as outcome 'cooldown'.
CREATE TABLE chat_ambient_settings (
    org_id uuid PRIMARY KEY REFERENCES organizations(id) ON DELETE CASCADE,
    cooldown_minutes integer NOT NULL CHECK (cooldown_minutes BETWEEN 0 AND 1440),
    updated_by uuid NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_outcome_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_outcome_check
    CHECK (outcome IN ('vetoed', 'decided', 'failed', 'cooldown')) NOT VALID;
