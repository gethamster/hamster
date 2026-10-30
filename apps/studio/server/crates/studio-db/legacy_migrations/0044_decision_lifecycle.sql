-- ADR 0007: decision state lives in OKF frontmatter at exact revisions. These rows
-- are authority receipts (who decided which reviewed revision, and the revision
-- that recorded it); they are never consulted as the effective decision state.
ALTER TABLE knowledge_file_acceptances ALTER COLUMN thread_id DROP NOT NULL;
ALTER TABLE knowledge_file_acceptances
    ADD COLUMN action text NOT NULL DEFAULT 'accept' CHECK (action IN ('accept', 'reject')),
    ADD COLUMN result_revision uuid,
    ADD COLUMN rationale text NOT NULL DEFAULT '',
    ADD COLUMN superseded jsonb NOT NULL DEFAULT '[]';
ALTER TABLE knowledge_file_acceptances
    ADD FOREIGN KEY (project_id, result_revision) REFERENCES knowledge_file_publications(project_id, revision);
CREATE INDEX knowledge_file_acceptances_file ON knowledge_file_acceptances(project_id, file_id, accepted_at);
-- Thread proposals point at a proposed file; applicability is derived from it.
ALTER TABLE knowledge_file_proposals ALTER COLUMN applicability SET DEFAULT '';
