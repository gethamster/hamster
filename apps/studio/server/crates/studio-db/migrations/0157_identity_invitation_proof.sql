-- An emailed invitation to an address whose identity can already sign in. Holding an address
-- proves nothing (open sign-up never checks the mailbox), so such an invitation admits its
-- identity only when that identity signs in carrying the join token mailed to `email`.
-- `join_token_hash` is the SHA-256 of that token; the token itself is never stored. A renewal
-- replaces it, so an earlier link stops working. A proof-required row without a hash admits
-- nobody. Rows from before these columns admit at sign-in as they did.
ALTER TABLE identity_invitations
    ADD COLUMN proof_required boolean NOT NULL DEFAULT false,
    ADD COLUMN email text,
    ADD COLUMN join_token_hash text;

-- A mailed join token the sign-in page holds for the sign-in that follows, bound to that
-- browser's login cookie (`binding_hash`) and kept no longer than the cookie lives. Only the
-- token's hash is kept. The sign-in that completes with this binding takes and deletes it.
CREATE TABLE identity_join_requests (
    binding_hash text PRIMARY KEY,
    issuer text NOT NULL,
    subject text NOT NULL,
    token_hash text NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '10 minutes'
);
