-- Slack notice when a production Signals incident opens (decision 741342c7, Option D, with the
-- per-project destinations setting and the 2026-12-22 principal DB review). Purely additive.
-- Generic tables use length CHECKs, not kind lists: every claim filters `kind = ANY(<known>)`,
-- so a new kind needs no migration and old pods never claim it.

-- Who gets a DM when a production incident opens. No row means the defaults (both on).
-- Who added an application is `telemetry_applications.created_by`.
CREATE TABLE telemetry_incident_destinations (
    project_id uuid PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    notify_admins boolean NOT NULL DEFAULT true,
    notify_adders boolean NOT NULL DEFAULT true,
    updated_by uuid REFERENCES users(id) ON DELETE SET NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- A project's Slack channel for one purpose (today `incidents`). New features use this table;
-- the thread-list and alignment channel tables move here in a later expand/contract change.
-- channel_id NULL means off. stopped_at: Hamster was removed, or the channel was archived.
-- Removing the Slack app removes the row; DM choices stay in their own table.
CREATE TABLE chat_project_channels (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    purpose text NOT NULL CHECK (char_length(purpose) BETWEEN 1 AND 64),
    channel_id text CHECK (channel_id IS NULL OR char_length(channel_id) BETWEEN 1 AND 256),
    channel_name text CHECK (channel_name IS NULL OR char_length(channel_name) BETWEEN 1 AND 256),
    stopped_at timestamptz,
    updated_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, project_id, purpose)
);

CREATE INDEX chat_project_channels_install_channel_idx
    ON chat_project_channels (install_id, channel_id)
    WHERE channel_id IS NOT NULL;

-- A Signals event cursor per project per consumer (today `incident_notices`). No row means not
-- enrolled: the consumer inserts the current head. claimed_until is a per-project lease while a
-- server reads, and then the time of the next read, so servers divide the work and no
-- transaction is held across Signals calls.
CREATE TABLE signals_event_cursors (
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    consumer text NOT NULL CHECK (char_length(consumer) BETWEEN 1 AND 64),
    cursor text NOT NULL CHECK (char_length(cursor) <= 256),
    claimed_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, consumer)
);

-- One channel post per kind and target per channel (today kind `incident`, target the incident).
-- Claimed with FOR UPDATE SKIP LOCKED and the claimed_until lease. Rows older than 30 days are
-- pruned. state is one of:
--   open    waits to be posted; retried until Slack takes it
--   posted  in the channel; detail.size above detail.count means its count must be edited
--   joined  shown by another row's message, named in detail.leader; never posted itself
--   closed  not posted: the channel, Slack app or project is gone, or Slack refused for good
CREATE TABLE chat_channel_posts (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    kind text NOT NULL CHECK (char_length(kind) BETWEEN 1 AND 64),
    target_id uuid NOT NULL,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    message_ts text CHECK (message_ts IS NULL OR char_length(message_ts) BETWEEN 1 AND 64),
    state text NOT NULL DEFAULT 'open' CHECK (char_length(state) BETWEEN 1 AND 32),
    -- A retry counter that prune ends within 30 days, like chat_prompts.attempts.
    -- squawk-ignore prefer-bigint-over-int
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    claimed_until timestamptz,
    next_attempt_at timestamptz,
    detail jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(detail) = 'object'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, channel_id, kind, target_id)
);

-- Claims, oldest first: posts to send, and posted ones whose count must be edited. The predicate
-- is the claim's own, so an idle poll reads no rows.
CREATE INDEX chat_channel_posts_due_idx
    ON chat_channel_posts (created_at)
    WHERE state = 'open' OR (state = 'posted'
        AND COALESCE((detail->>'size')::bigint, 1) > COALESCE((detail->>'count')::bigint, 1));

-- Pruning by age.
CREATE INDEX chat_channel_posts_created_idx
    ON chat_channel_posts (created_at);
