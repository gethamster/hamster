-- Agent identities survive process and sandbox generations. Resource grants
-- remain System-owned; this table binds them to the installation's issuer.
CREATE TABLE agent_principals (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 resource_id UUID NOT NULL REFERENCES resources(id),
 kind TEXT NOT NULL CHECK(kind IN ('discovery','delivery')),
 issuer TEXT NOT NULL,
 subject TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','active','revoked')),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(kind,resource_id),
 UNIQUE(issuer,subject)
);
ALTER TABLE team_work ADD COLUMN agent_principal_id UUID;
ALTER TABLE team_work ADD CONSTRAINT team_work_agent_principal_fkey
 FOREIGN KEY(agent_principal_id) REFERENCES agent_principals(id) NOT VALID;
ALTER TABLE team_workspaces ADD COLUMN agent_principal_id UUID;
ALTER TABLE team_workspaces ADD CONSTRAINT team_workspaces_agent_principal_fkey
 FOREIGN KEY(agent_principal_id) REFERENCES agent_principals(id) NOT VALID;
