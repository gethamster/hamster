-- Existing connections retain their prior checks. New API keys have no database
-- credential columns: only a deterministic, organization-authorized provider name.
ALTER TABLE model_connections DROP CONSTRAINT model_connections_provider_check;
ALTER TABLE model_connections ADD CONSTRAINT model_connections_provider_check
 CHECK(provider IN ('openai.responses','anthropic.messages','google.vertex.chat','openrouter.chat','tuara.chat')) NOT VALID;
ALTER TABLE model_connections DROP CONSTRAINT model_connection_active_state;
ALTER TABLE model_connections ADD CONSTRAINT model_connection_active_state CHECK(
 state <> 'active' OR
 (provider='google.vertex.chat' AND provider_binding IS NOT NULL AND jsonb_typeof(provider_binding)='object') OR
 COALESCE((provider IN ('openrouter.chat','tuara.chat') AND ownership='customer'
  AND provider_binding IS NOT NULL AND provider_binding->>'kind'='openshell'
  AND provider_binding->>'providerName'=(CASE provider WHEN 'openrouter.chat' THEN 'openrouter-' ELSE 'tuara-' END || replace(id::text,'-',''))), false) OR
 (provider IN ('openai.responses','anthropic.messages','google.vertex.chat') AND enrollment_id IS NOT NULL
  AND google_subject IS NOT NULL AND exchange_verified_at IS NOT NULL AND inference_verified_at IS NOT NULL)
) NOT VALID;
