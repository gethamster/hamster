-- Additive: all existing rows already satisfy this expanded set.
-- Existing permits and readers retain their provider values.
ALTER TABLE model_call_permits DROP CONSTRAINT model_call_permits_provider_check;
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_provider_check CHECK (
 provider IN ('openai.responses','openai.chat','anthropic.messages','google.vertex.chat','openrouter.chat','tuara.chat')
) NOT VALID;
