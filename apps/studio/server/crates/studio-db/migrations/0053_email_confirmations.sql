-- Email is proposed input until its mapped member confirms the exact envelope in Studio.
-- The binding UUID is reused on re-enrollment; a monotonic epoch prevents old authority reviving.
ALTER TABLE intelligence_channel_bindings ADD COLUMN email_confirmation_epoch bigint NOT NULL DEFAULT 1;
CREATE FUNCTION email_binding_epoch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.email_confirmation_epoch := OLD.email_confirmation_epoch;
    IF (NEW.org_id,NEW.connection_id,NEW.provider,NEW.provider_workspace,NEW.external_member_id,
        NEW.actor_id,NEW.resource_id,NEW.revoked_at) IS DISTINCT FROM
       (OLD.org_id,OLD.connection_id,OLD.provider,OLD.provider_workspace,OLD.external_member_id,
        OLD.actor_id,OLD.resource_id,OLD.revoked_at)
       AND (OLD.provider='email' OR NEW.provider='email')
    THEN NEW.email_confirmation_epoch := OLD.email_confirmation_epoch + 1; END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER email_binding_epoch BEFORE UPDATE ON intelligence_channel_bindings
    FOR EACH ROW EXECUTE FUNCTION email_binding_epoch();
CREATE TABLE email_confirmations (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id),
    connection_id uuid NOT NULL,
    binding_id uuid NOT NULL REFERENCES intelligence_channel_bindings(id),
    binding_epoch bigint NOT NULL,
    actor_id uuid NOT NULL REFERENCES users(id),
    resource_id uuid NOT NULL REFERENCES resources(id),
    uid_validity bigint NOT NULL CHECK (uid_validity BETWEEN 1 AND 4294967295),
    uid bigint NOT NULL CHECK (uid BETWEEN 1 AND 4294967295),
    envelope jsonb NOT NULL CHECK (octet_length(envelope::text) <= 128000),
    digest text NOT NULL CHECK (length(digest) = 64),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','confirmed','declined')),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT (now() + interval '15 minutes'),
    confirmed_at timestamptz,
    event_id uuid REFERENCES intelligence_events(id),
    UNIQUE (connection_id, uid_validity, uid),
    CHECK ((state = 'confirmed') = (confirmed_at IS NOT NULL)),
    CHECK (event_id IS NULL OR state = 'confirmed'),
    CHECK (expires_at = created_at + interval '15 minutes')
);
CREATE INDEX email_confirmations_actor ON email_confirmations(actor_id, state, created_at);
CREATE INDEX email_confirmations_connection ON email_confirmations(connection_id, state, created_at);
CREATE FUNCTION email_confirmation_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.id,NEW.org_id,NEW.connection_id,NEW.binding_id,NEW.actor_id,NEW.resource_id,
        NEW.binding_epoch,NEW.uid_validity,NEW.uid,NEW.envelope,NEW.digest,NEW.created_at,NEW.expires_at)
       IS DISTINCT FROM
       (OLD.id,OLD.org_id,OLD.connection_id,OLD.binding_id,OLD.actor_id,OLD.resource_id,
        OLD.binding_epoch,OLD.uid_validity,OLD.uid,OLD.envelope,OLD.digest,OLD.created_at,OLD.expires_at)
       OR (OLD.state <> 'pending' AND NEW.state <> OLD.state)
       OR (OLD.event_id IS NOT NULL AND NEW.event_id IS DISTINCT FROM OLD.event_id)
       OR (OLD.confirmed_at IS NOT NULL AND NEW.confirmed_at IS DISTINCT FROM OLD.confirmed_at)
    THEN RAISE EXCEPTION 'email confirmation envelope and decision are immutable'; END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER email_confirmation_immutable BEFORE UPDATE ON email_confirmations
    FOR EACH ROW EXECUTE FUNCTION email_confirmation_immutable();

-- Older email input never carried member confirmation. Preserve its record and any unknown
-- delivery evidence, but remove it from automatic dispatch/retry. The new runtime also denies
-- those legacy conversation contexts. Quiesce old email pollers before applying this migration.
UPDATE intelligence_events
SET state='suppressed', lease_id=NULL, lease_owner=NULL, lease_until=NULL,
    receipt=COALESCE(receipt,'{}'::jsonb)||jsonb_build_object('suppressedReason','email-confirmation-required','deliveryConfirmed',false),
    updated_at=now()
WHERE kind='channel.message' AND state IN ('queued','leased','unknown')
  AND ((direction='inbox' AND producer='system-agent:channel:email')
    OR (direction='outbox' AND payload->>'provider'='email'));
