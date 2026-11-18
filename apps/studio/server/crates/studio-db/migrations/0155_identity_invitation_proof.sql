-- An emailed invitation to an address whose identity can already sign in. Holding an address
-- proves nothing (open sign-up never checks the mailbox), so such an invitation admits its
-- identity only when that identity signs in carrying the code the identity service mailed to
-- `email`. `proof_failures` counts wrong codes; enough of them end the invitation. Rows from
-- before this column admit at sign-in as they did.
ALTER TABLE identity_invitations
    ADD COLUMN proof_required boolean NOT NULL DEFAULT false,
    ADD COLUMN email text,
    ADD COLUMN proof_failures bigint NOT NULL DEFAULT 0;

-- A mailed join code the sign-in page holds for the sign-in that follows, bound to that
-- browser's login cookie (`binding_hash`) and kept no longer than the cookie lives. The
-- sign-in that completes with this binding takes and deletes it.
CREATE TABLE identity_join_requests (
    binding_hash text PRIMARY KEY,
    issuer text NOT NULL,
    subject text NOT NULL,
    code text NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '10 minutes'
);
