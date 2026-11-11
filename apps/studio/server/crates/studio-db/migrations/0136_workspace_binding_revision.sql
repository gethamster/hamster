-- The application revision of the organization execution grant a team workspace
-- generation booted with, as its lifecycle owner reported it at activation. The agent in
-- that generation accepts no other revision, so Studio signs for this one while the
-- binding is active, and a release that changes only the revision needs no new
-- generation. Null: the owner reported none, and Studio signs for the conversation's own.
ALTER TABLE team_workspace_bindings ADD COLUMN application_revision text;
