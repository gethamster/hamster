-- Record whether a chat ask or channel thread originated from a conversation shared
-- outside this workspace (e.g. Slack Connect) or from an unknown provider.
-- Defaults to true (fail closed) so existing rows and older Studio builds are treated
-- as external until verified internal.
ALTER TABLE chat_ask_audiences
    ADD COLUMN external boolean NOT NULL DEFAULT true;

ALTER TABLE intelligence_channel_threads
    ADD COLUMN external boolean NOT NULL DEFAULT true;
