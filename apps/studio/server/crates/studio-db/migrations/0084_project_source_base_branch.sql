-- Existing repositories keep following their recorded GitHub default branch.
ALTER TABLE project_repositories ADD COLUMN base_branch text;
ALTER TABLE project_repositories
    ADD CONSTRAINT project_repositories_base_branch_length
    CHECK (base_branch IS NULL OR length(base_branch) BETWEEN 1 AND 255) NOT VALID;
