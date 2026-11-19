-- A person, or an instance administrator for everyone, chooses how much the Discovery model reasons. No row means the model's own default.
CREATE TABLE provider_model_reasoning (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id text NOT NULL CHECK (length(tenant_id) BETWEEN 1 AND 128),
    scope text NOT NULL CHECK (scope IN ('personal', 'instance')),
    owner_user_id uuid,
    role text NOT NULL CHECK (role = 'discovery'),
    effort text NOT NULL CHECK (effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max')),
    updated_by uuid NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((scope = 'personal' AND owner_user_id IS NOT NULL) OR (scope = 'instance' AND owner_user_id IS NULL)),
    UNIQUE NULLS NOT DISTINCT (tenant_id, scope, owner_user_id, role)
);
