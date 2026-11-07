-- When Studio last checked the base-branch policy of a repository it created.
-- Creation sets it once it has protected the repository. A repository Studio created
-- without it (every one created before this migration) is checked after Studio starts
-- (`source::converge_policies`), which replaces the rule creation set before
-- `system-source-no-delete` existed and then sets it.
ALTER TABLE our_git_repositories
    ADD COLUMN policy_checked_at timestamptz;
