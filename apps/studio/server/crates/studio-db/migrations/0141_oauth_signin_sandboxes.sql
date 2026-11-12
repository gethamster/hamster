-- A sandbox Studio placed to run one member's subscription sign-in client
-- (`ps-<12 hex>` from the attempt id). The row is written before the sandbox is
-- created and removed once it is deleted, so a Studio that stops mid-sign-in
-- still deletes it: sandbox access lists nothing for Studio. Sandbox access asks
-- Studio about each call on a `ps-` sandbox; the row names the member it serves.
-- No foreign keys: a removed member or organization must not drop the record
-- Studio needs to delete the sandbox.
CREATE TABLE oauth_signin_sandboxes (
    attempt_id UUID PRIMARY KEY,
    name TEXT NOT NULL UNIQUE CHECK (name ~ '^ps-[0-9a-f]{12}$'),
    org_id UUID NOT NULL,
    actor_id UUID NOT NULL,
    sandbox_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
