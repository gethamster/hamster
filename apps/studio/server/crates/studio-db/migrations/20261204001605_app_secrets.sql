-- App secrets people save inside the app, encrypted one secret at a time with a key the
-- install gives Studio (AES-256-GCM). A row holds only the key ID, the nonce and the
-- ciphertext with its tag; other tables name a row as `studio-secret-<id>`.
-- `moved_from` is the Google Secret Manager reference a row was moved from by the one-time
-- move, so the move can be reversed; rows saved in the app leave it empty.
CREATE TABLE app_secrets (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL,
    key_id TEXT NOT NULL CHECK (key_id ~ '^[A-Za-z0-9-]{1,32}$'),
    nonce BYTEA NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext BYTEA NOT NULL CHECK (octet_length(ciphertext) BETWEEN 16 AND 65552),
    moved_from TEXT CHECK (char_length(moved_from) BETWEEN 1 AND 256),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX app_secrets_key_id_idx ON app_secrets (key_id);
