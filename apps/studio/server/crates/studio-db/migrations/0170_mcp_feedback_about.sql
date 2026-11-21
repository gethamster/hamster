-- What a report is about: a tool, or the product itself. The duplicate
-- fingerprint and the hourly limit both include this column, so one subject
-- cannot use up the other's 20 reports an hour. Existing rows are tool reports.
ALTER TABLE mcp_feedback
    ADD COLUMN about text NOT NULL DEFAULT 'tool' CHECK (about IN ('tool', 'product'));
