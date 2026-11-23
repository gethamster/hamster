-- Which decision model judges ambient engagement (features/slack-and-teams-team-bots.md, §12).
-- One row per organization, optionally one more per project that overrides it. No row means the
-- default: Jev through the instance's own key or the model broker. A bring-your-own key lives in
-- the secret store; this table keeps only its reference, never the key.
CREATE TABLE chat_decision_providers (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    project_id uuid,
    provider text NOT NULL CHECK (provider IN ('typesafe', 'gemini', 'openai', 'azure_foundry')),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 256),
    -- The provider's own address, for a provider whose host is the customer's (azure_foundry).
    endpoint text CHECK (char_length(endpoint) BETWEEN 1 AND 512),
    secret_reference text CHECK (char_length(secret_reference) BETWEEN 1 AND 256),
    -- Thresholds belong to a provider and model version. Jev falls back to its tuned defaults
    -- when a value is null; every other provider needs all three.
    engage_threshold double precision CHECK (engage_threshold BETWEEN 0 AND 1),
    reply_threshold double precision CHECK (reply_threshold BETWEEN 0 AND 1),
    addressee_threshold double precision CHECK (addressee_threshold BETWEEN 0 AND 1),
    updated_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id) ON DELETE CASCADE,
    CHECK (provider = 'typesafe' OR (engage_threshold IS NOT NULL AND reply_threshold IS NOT NULL AND addressee_threshold IS NOT NULL))
);
CREATE UNIQUE INDEX chat_decision_providers_org ON chat_decision_providers (org_id) WHERE project_id IS NULL;
CREATE UNIQUE INDEX chat_decision_providers_project ON chat_decision_providers (org_id, project_id) WHERE project_id IS NOT NULL;
