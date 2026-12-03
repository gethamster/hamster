-- Track unfurled Hamster links in Slack so their cards update live (event-driven)
-- when thread, change, knowledge, or incident state transitions occur.
CREATE TABLE IF NOT EXISTS chat_unfurls (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    install_id UUID NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    org_id UUID NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    channel_id TEXT NOT NULL,
    message_ts TEXT NOT NULL,
    sharer_actor_id UUID NOT NULL,
    channel_kind TEXT NOT NULL,
    links JSONB NOT NULL,
    card_hash TEXT NOT NULL,
    dirty_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL DEFAULT now() + interval '7 days',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (install_id, channel_id, message_ts)
);

CREATE INDEX IF NOT EXISTS chat_unfurls_dirty_idx
    ON chat_unfurls (dirty_at)
    WHERE dirty_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS chat_unfurls_expires_idx
    ON chat_unfurls (expires_at);

CREATE TABLE IF NOT EXISTS chat_unfurl_targets (
    unfurl_id UUID NOT NULL REFERENCES chat_unfurls(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    entity_id UUID NOT NULL,
    PRIMARY KEY (unfurl_id, kind, entity_id)
);

CREATE INDEX IF NOT EXISTS chat_unfurl_targets_lookup_idx
    ON chat_unfurl_targets (kind, entity_id);
