-- Slack origin feedback switch (decision "A thread started from a Slack conversation posts its
-- review-worthy progress back there"). An admin turns it off per Slack install in Settings, with
-- no deploy: threads then post nothing to their origin Slack conversation and replies there stay
-- in Slack. On by default.
ALTER TABLE chat_installs ADD COLUMN IF NOT EXISTS origin_feedback boolean NOT NULL DEFAULT true;
