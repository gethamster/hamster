-- What GitHub listed a member reaching through the App when they linked, with
-- their own token: per installation id, the repository ids they can push to.
-- In key mode a member lists and chooses only from it. In access mode sandbox
-- access keeps the reach it lists from, and Studio reads this column only as
-- whether a reach was recorded. Either way, disconnecting an installation from
-- the last organization that connects it removes it here. NULL for a link made
-- before it was recorded: that member reconnects GitHub once to list
-- repositories again.
ALTER TABLE member_github_accounts ADD COLUMN reach jsonb;
