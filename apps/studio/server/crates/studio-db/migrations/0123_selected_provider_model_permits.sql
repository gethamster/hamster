-- Hosted selected providers reuse single-use admission and accounting.
-- Existing calls keep their model_connections foreign key and credential owner.
-- New selected-provider calls use the alternate FK; readers coalesce both IDs.
-- squawk-ignore ban-drop-not-null
ALTER TABLE model_call_permits ALTER COLUMN connection_id DROP NOT NULL;
ALTER TABLE model_call_permits ADD COLUMN provider_connection_id UUID;
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_provider_connection_id_fkey
 FOREIGN KEY (provider_connection_id) REFERENCES provider_connections(id) NOT VALID;
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_connection_owner CHECK (
 (connection_id IS NOT NULL) <> (provider_connection_id IS NOT NULL)
) NOT VALID;
ALTER TABLE model_call_permits DROP CONSTRAINT model_call_permits_provider_check;
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_provider_check CHECK (
 provider IN ('openai.responses','anthropic.messages','google.vertex.chat','openrouter.chat','tuara.chat')
) NOT VALID;
