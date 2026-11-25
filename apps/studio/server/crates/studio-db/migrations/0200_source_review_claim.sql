-- The approval that is calling GitHub for this operation's change. An approval sets `claim`
-- to its own token in a short transaction, calls GitHub with no transaction open, then
-- records the result and clears the claim; a GitHub error clears it too. While a claim is
-- fresh (`claimed_at` within the lease in `source/changes/github.rs`), another approval of
-- the same change loses at once. An expired claim, left by a Studio that stopped mid-call,
-- is taken over. NULL when no approval is calling GitHub. An older Studio still running
-- during the deploy does not read or write these columns.
ALTER TABLE source_review_operations
    ADD COLUMN claim uuid,
    ADD COLUMN claimed_at timestamptz;
