-- What a report is about: a tool, or the product itself. The duplicate check
-- and the hourly limit both compare this column, so one subject cannot use up
-- the other's 20 reports an hour. Existing rows are tool reports, and their
-- stored digests stay valid: the digest does not include this column.
ALTER TABLE mcp_feedback
    ADD COLUMN about text NOT NULL DEFAULT 'tool' CHECK (about IN ('tool', 'product'));
