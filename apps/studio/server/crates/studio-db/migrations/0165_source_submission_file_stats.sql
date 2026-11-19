-- The per-file line counts a thread's status shows for a submission, kept once they are
-- read so a status read does not download the branch from Our Git again. They hold the
-- base and head commits they were counted between ({"base","head","files"}); a row whose
-- base_sha or head_sha no longer matches them counts again. Null until first read.
ALTER TABLE source_submissions
    ADD COLUMN file_stats jsonb;
