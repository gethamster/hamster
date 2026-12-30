-- A thread's own Git sign-in for one repository it works in. The sandbox gateway keeps the
-- token; Studio keeps its SHA-256 hash and checks each Git request against it. A row stays
-- as 'revoking' until the gateway has deleted the credential, also when what it names is
-- gone, so it has no foreign keys.
CREATE TABLE thread_git_connections (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    org_id uuid NOT NULL,
    -- The member who started the thread, as whom Studio stores the credential.
    actor_id uuid NOT NULL,
    -- The repository's connection configuration this sign-in was made from.
    public_config jsonb NOT NULL,
    token_hash text NOT NULL UNIQUE,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','active','revoking')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX thread_git_connections_current
    ON thread_git_connections (thread_id, repository_id) WHERE state <> 'revoking';
