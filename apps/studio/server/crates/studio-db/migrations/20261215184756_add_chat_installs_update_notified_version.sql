ALTER TABLE chat_installs
    ADD COLUMN IF NOT EXISTS update_notified_version bigint NOT NULL DEFAULT 0;
