-- Google can use the broker's verified platform enrollment as well as a
-- directly configured native Vertex binding. Both retain their own proof.
ALTER TABLE model_connections DROP CONSTRAINT model_connection_active_state;
ALTER TABLE model_connections ADD CONSTRAINT model_connection_active_state CHECK (
 state <> 'active' OR
 (provider='google.vertex.chat' AND provider_binding IS NOT NULL AND jsonb_typeof(provider_binding)='object') OR
 (enrollment_id IS NOT NULL AND google_subject IS NOT NULL AND exchange_verified_at IS NOT NULL AND inference_verified_at IS NOT NULL)
) NOT VALID;
