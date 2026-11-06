-- The Slack channel integration is removed; email is the only organization channel.
-- Delete Slack member bindings (and any email confirmation that could reference one) and
-- Slack connection requests, then narrow both provider checks. The deletes run first in this
-- transaction, so every remaining row satisfies the narrowed checks: they are added NOT VALID
-- to avoid a validating scan under lock, and a later migration may validate them.
DELETE FROM email_confirmations
WHERE binding_id IN (SELECT id FROM intelligence_channel_bindings WHERE provider = 'slack');
DELETE FROM intelligence_channel_bindings WHERE provider = 'slack';
DELETE FROM intelligence_connection_requests WHERE provider = 'slack';

ALTER TABLE intelligence_channel_bindings DROP CONSTRAINT intelligence_channel_bindings_provider_check;
ALTER TABLE intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_provider_check
    CHECK (provider IN ('email')) NOT VALID;

ALTER TABLE intelligence_connection_requests DROP CONSTRAINT intelligence_connection_requests_provider_check;
ALTER TABLE intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_provider_check
    CHECK (provider IN ('claude', 'openai', 'grok', 'other', 'email')) NOT VALID;
