-- An invitation carries the access it grants (decision "An invite carries its project access,
-- applied when the person accepts"). `projects` lists the projects the person joins; null
-- means every project, as before. `tier` is the role they join with (1 Read only,
-- 2 Contributor, 3 Admin); null means Contributor, as before. `note` is the inviter's
-- optional personal note, shown in the invitation email. Studio applies the access in the
-- transaction that admits the person, so they never hold more than the invitation names.
--
-- An invitation with projects or a role other than Contributor is stored with
-- `proof_required` and no `join_token_hash`, which a Studio from before these columns reads
-- as "admits nobody": during a rolling update or a rollback it keeps the invitation pending
-- instead of admitting the person with other access. Its own mailed-link proof, when it needs
-- one, is `scope_join_token_hash`, which only a Studio that applies the access reads.
-- `tier` matches authz_roles.tier (smallint): it holds 1 to 3.
ALTER TABLE identity_invitations
    ADD COLUMN projects uuid[],
    -- squawk-ignore prefer-bigint-over-smallint
    ADD COLUMN tier smallint,
    ADD COLUMN note text,
    ADD COLUMN scope_join_token_hash text;
