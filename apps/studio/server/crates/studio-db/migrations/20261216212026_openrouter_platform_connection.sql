-- Broker-owned OpenRouter needs no tenant key. Preserve all existing connection states.
ALTER TABLE model_connections DROP CONSTRAINT model_connection_active_state;
ALTER TABLE model_connections ADD CONSTRAINT model_connection_active_state CHECK(
 state <> 'active' OR
 (provider='google.vertex.chat' AND provider_binding IS NOT NULL AND jsonb_typeof(provider_binding)='object') OR
 COALESCE((provider IN ('openrouter.chat','tuara.chat') AND ownership='customer'
  AND provider_binding IS NOT NULL AND provider_binding->>'kind'='openshell'
  AND provider_binding->>'providerName'=(CASE provider WHEN 'openrouter.chat' THEN 'openrouter-' ELSE 'tuara-' END || replace(id::text,'-',''))), false) OR
 (provider IN ('openai.responses','anthropic.messages','google.vertex.chat') AND enrollment_id IS NOT NULL
  AND google_subject IS NOT NULL AND exchange_verified_at IS NOT NULL AND inference_verified_at IS NOT NULL)
 OR COALESCE((provider='anthropic.messages' AND ownership='platform'
   AND provider_binding->>'kind'='bedrock'
   AND jsonb_typeof(provider_binding->'region')='string'
   AND jsonb_typeof(provider_binding->'model_id')='string'), false)
 OR COALESCE((provider='openrouter.chat' AND ownership='platform'
   AND provider_binding->>'kind'='openrouter'
   AND jsonb_typeof(provider_binding->'model_id')='string'), false)
) NOT VALID;
