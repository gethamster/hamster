-- A native Vertex binding contains only the VM's public model identity.
-- Brought from main's 0033_native_vertex_model_access onto the squashed baseline;
-- 0005 validates the constraints added here.
ALTER TABLE model_connections DROP CONSTRAINT model_connections_provider_check;
ALTER TABLE model_connections ADD CONSTRAINT model_connections_provider_check
 CHECK(provider IN ('openai.responses','anthropic.messages','google.vertex.chat')) NOT VALID;
ALTER TABLE model_connections ADD COLUMN provider_binding JSONB;
ALTER TABLE model_connections ADD CONSTRAINT native_vertex_platform_owner
 CHECK(provider <> 'google.vertex.chat' OR ownership='platform') NOT VALID;
ALTER TABLE model_connections DROP CONSTRAINT model_connections_check1;
ALTER TABLE model_connections ADD CONSTRAINT model_connection_active_state CHECK(
 state <> 'active' OR
 (provider='google.vertex.chat' AND provider_binding IS NOT NULL AND jsonb_typeof(provider_binding)='object') OR
 (provider<>'google.vertex.chat' AND enrollment_id IS NOT NULL AND google_subject IS NOT NULL AND exchange_verified_at IS NOT NULL AND inference_verified_at IS NOT NULL)
) NOT VALID;
ALTER TABLE model_call_permits DROP CONSTRAINT model_call_permits_provider_check;
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_provider_check
 CHECK(provider IN ('openai.responses','anthropic.messages','google.vertex.chat')) NOT VALID;
ALTER TABLE model_call_permits ADD COLUMN native_call BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE model_call_permits ADD CONSTRAINT native_vertex_accounting
 CHECK(NOT native_call OR provider='google.vertex.chat') NOT VALID;
