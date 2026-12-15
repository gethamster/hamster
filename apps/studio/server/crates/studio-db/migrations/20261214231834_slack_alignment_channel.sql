-- Slack Alignment / Decisions Channel for whole-team knowledge decision proposals.
-- Purely additive, zero-downtime migration.

-- 1. Optional org-wide default private Slack channel for team-wide decision proposals.
--    NULL means Off (explicit opt-in).
ALTER TABLE chat_installs
    ADD COLUMN alignment_channel text
    CHECK (alignment_channel IS NULL OR char_length(alignment_channel) BETWEEN 1 AND 256);

-- 2. Optional per-project overrides (mirrors slack_thread_list_project_channels).
--    No row = inherit chat_installs.alignment_channel.
--    Non-null channel_id = route project to that private channel.
--    NULL channel_id = explicitly Off for this project.
CREATE TABLE slack_alignment_project_channels (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    channel_id text CHECK (channel_id IS NULL OR char_length(channel_id) BETWEEN 1 AND 256),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, project_id)
);

CREATE INDEX slack_alignment_project_channels_install_channel_idx
    ON slack_alignment_project_channels (install_id, channel_id)
    WHERE channel_id IS NOT NULL;

-- 3. Shared alignment-channel decision cards (separate from per-user chat_prompts).
CREATE TABLE slack_alignment_cards (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    document_id uuid NOT NULL,
    asked_revision uuid NOT NULL,
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    message_ts text CHECK (message_ts IS NULL OR char_length(message_ts) <= 64),
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'settled', 'closed')),
    detail jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(detail) = 'object'),
    attempts integer NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- At most one open card per (install, document), while allowing re-proposals after rejection.
CREATE UNIQUE INDEX slack_alignment_cards_open_once
    ON slack_alignment_cards (install_id, document_id)
    WHERE state = 'open';

-- O(1) lookup for interactive button clicks and thread replies.
CREATE INDEX slack_alignment_cards_message_idx
    ON slack_alignment_cards (install_id, channel_id, message_ts)
    WHERE message_ts IS NOT NULL;

-- Fast worker polling for unposted cards and pending outcome renders.
CREATE INDEX slack_alignment_cards_unposted_idx
    ON slack_alignment_cards (created_at)
    WHERE message_ts IS NULL AND state = 'open';

CREATE INDEX slack_alignment_cards_unshown_outcome_idx
    ON slack_alignment_cards (updated_at)
    WHERE message_ts IS NOT NULL AND detail ? 'outcome' AND NOT (detail ? 'shown');
