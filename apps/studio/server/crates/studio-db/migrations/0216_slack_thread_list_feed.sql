-- Internal agent connection that observes thread.updated and thread.activity for the list
-- channel, independent of direct-message prompts. Subscriptions start from when the channel is
-- set; they do not replay history.

ALTER TABLE chat_installs
    ADD COLUMN thread_list_connection uuid REFERENCES agent_connections(id) ON DELETE SET NULL;