-- Decision spend on the Usage page (features/slack-and-teams-team-bots.md, sections 11 and 12,
-- as amended on 24 Nov 2026: Jev through OpenRouter, each call attributed to its org,
-- project, channel and tier).
--
-- chat_decisions already names the provider, model, input tokens, organization (through its
-- install), channel (conversation_id) and tier (kind). It now also keeps the project whose
-- settings the decision used and what the call cost in USD when the provider reports it
-- (OpenRouter's usage.cost). Both are null for older decisions and for calls that report no
-- cost. The provider may now be 'openrouter': an organization's own OpenRouter key.
ALTER TABLE chat_decisions
    ADD COLUMN project_id uuid,
    ADD COLUMN cost_usd double precision CHECK (cost_usd >= 0);

ALTER TABLE chat_decision_providers DROP CONSTRAINT chat_decision_providers_provider_check;
ALTER TABLE chat_decision_providers ADD CONSTRAINT chat_decision_providers_provider_check
    CHECK (provider IN ('typesafe', 'openrouter', 'gemini', 'openai', 'azure_foundry')) NOT VALID;
