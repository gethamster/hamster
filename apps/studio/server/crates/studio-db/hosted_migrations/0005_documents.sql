CREATE TABLE documents (
 document_id UUID PRIMARY KEY REFERENCES resources(id),
 snapshot BYTEA NOT NULL,
 snapshot_sequence BIGINT NOT NULL DEFAULT 0,
 sequence BIGINT NOT NULL DEFAULT 0,
 initial_document JSONB NOT NULL,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE document_updates (
 document_id UUID NOT NULL REFERENCES documents(document_id),
 sequence BIGINT NOT NULL,
 actor_id UUID NOT NULL REFERENCES users(id),
 update_data BYTEA NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(document_id,sequence)
);
CREATE TABLE document_checkpoints (
 id UUID PRIMARY KEY,
 document_id UUID NOT NULL REFERENCES documents(document_id),
 sequence BIGINT NOT NULL,
 snapshot BYTEA NOT NULL,
 document JSONB NOT NULL,
 body TEXT NOT NULL,
 actor_id UUID NOT NULL REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX document_checkpoints_history ON document_checkpoints(document_id,created_at);
CREATE TABLE document_connection_grants (
 token_hash TEXT PRIMARY KEY,
 document_id UUID NOT NULL REFERENCES documents(document_id),
 actor_id UUID NOT NULL REFERENCES users(id),
 session_id UUID NOT NULL,
 expires_at TIMESTAMPTZ NOT NULL,
 consumed_at TIMESTAMPTZ
);
CREATE INDEX document_connection_grants_expiry ON document_connection_grants(expires_at);
