-- Existing items start at zero. A project clock advances in the same transaction as
-- the affected item, so two writers cannot commit in reverse cursor order.
CREATE TABLE media_project_clocks (
    project_id uuid PRIMARY KEY,
    revision bigint NOT NULL
);
ALTER TABLE media ADD COLUMN change_revision bigint DEFAULT 0;
-- The media table holds small metadata only. The migration lock timeout bounds the wait.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX media_project_changes ON media (project_id, change_revision, id);

-- One current object reference (or a tombstone) per stable document. The head lock
-- serializes publications. No document bodies or conversation state are stored here.
ALTER TABLE knowledge_file_heads ADD COLUMN indexed_revision uuid;
ALTER TABLE knowledge_file_heads ADD COLUMN change_version bigint DEFAULT 0;
CREATE TABLE knowledge_project_files (
    project_id uuid NOT NULL,
    id uuid NOT NULL,
    version bigint NOT NULL,
    path text,
    object_ref jsonb,
    PRIMARY KEY (project_id, id)
);
-- Empty table in this transaction.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX knowledge_project_changes ON knowledge_project_files (project_id, version, id);
