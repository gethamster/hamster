-- Decision spend on the Usage page (features/slack-and-teams-team-bots.md, sections 11 and 12,
-- as amended on 24 Nov 2026: Jev through OpenRouter, each call attributed to its org,
-- project, channel and tier).
--
-- chat_decisions already names the provider, model, input tokens, organization (through its
-- install), channel (conversation_id) and tier (kind). It now also keeps the project whose
-- settings the decision used and what the call cost in USD when the provider reports it
-- (OpenRouter's usage.cost). Both are null for older decisions and for calls that report no
-- cost. Decision calls on the platform key reach OpenRouter only through the model broker;
-- provider then records the upstream the broker used ('openrouter').
ALTER TABLE chat_decisions
    ADD COLUMN project_id uuid,
    ADD COLUMN cost_usd double precision CHECK (cost_usd >= 0);


-- A key stored for Jev before this release was a TypeSafe key. Jev's own key is now the
-- team's OpenRouter key, which the broker would send to OpenRouter and fail, leaving that
-- organization's bot silent. Drop the reference so the choice falls back to the platform key
-- through the broker; an admin who wants their own OpenRouter key saves it again. The secret
-- itself stays in the secret store, unreferenced. No row matches when no key was stored.
UPDATE chat_decision_providers
    SET secret_reference = NULL, updated_at = now()
    WHERE provider = 'typesafe' AND secret_reference IS NOT NULL;
