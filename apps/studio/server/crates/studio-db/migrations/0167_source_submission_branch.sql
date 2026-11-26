-- A change raised from a branch a member pushed to Our Git names that branch. NULL keeps
-- today's meaning: the thread's own branch threads/<thread_id>. Studio never writes to a
-- named branch: it fetches it to freeze, review and merge the change.
ALTER TABLE source_submissions
    ADD COLUMN source_branch text;

ALTER TABLE source_submissions
    ADD CONSTRAINT source_submissions_source_branch_check
    CHECK (source_branch IS NULL OR (length(source_branch) BETWEEN 1 AND 255
           AND source_branch NOT LIKE 'threads/%')) NOT VALID;

-- One open change per thread, repository and raised branch: raising the branch again
-- freezes that change at the new head instead of opening a second one, and this index is
-- the lookup. source_submissions is small (one row per review request, with only its
-- primary key today), so building the index under the write lock is a short scan.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX source_submissions_open_branch_idx
    ON source_submissions (thread_id, repository_id, source_branch)
    WHERE source_branch IS NOT NULL AND state IN ('pending', 'held');
