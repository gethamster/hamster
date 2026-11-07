-- Repositories Studio created before `system-source-no-delete` existed may carry the
-- base-branch rule that let the Source principal delete the base branch. This marks
-- every repository Studio created (its connection's slot is `source-create-<id>`);
-- Studio checks each one's policy after it starts (`source::converge_policies`),
-- replaces exactly that rule with the one creation now sets, and clears the mark.
-- Repositories created later are protected by creation itself and stay unmarked.
ALTER TABLE our_git_repositories
    ADD COLUMN legacy_policy boolean NOT NULL DEFAULT false;

UPDATE our_git_repositories r SET legacy_policy = true
FROM provider_connections p
WHERE p.id = r.id AND p.slot = 'source-create-' || r.id::text;
