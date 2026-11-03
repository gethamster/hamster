-- GitHub App connections. An organization connects GitHub App installations;
-- each project selects the installation repositories its threads work on; each
-- member links their own GitHub account so their changes are authored by them.
-- No GitHub credential is stored here: installation tokens are minted on demand
-- and member tokens live only in the tenant's OpenShell gateway.

-- One-time browser flows for linking a member account or connecting an installation.
CREATE TABLE github_flows (
  state_hash text PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  org_id uuid REFERENCES organizations(id) ON DELETE CASCADE,
  purpose text NOT NULL CHECK (purpose IN ('link','install')),
  installation_id bigint,
  return_to text NOT NULL DEFAULT 'github',
  expires_at timestamptz NOT NULL,
  CHECK ((purpose='install') = (org_id IS NOT NULL))
);

CREATE TABLE github_installations (
  org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  installation_id bigint NOT NULL,
  account_login text NOT NULL,
  account_type text NOT NULL,
  connected_by uuid REFERENCES users(id) ON DELETE SET NULL,
  connected_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (org_id, installation_id)
);

CREATE TABLE project_repositories (
  project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  org_id uuid NOT NULL,
  installation_id bigint NOT NULL,
  repository_id bigint NOT NULL,
  full_name text NOT NULL CHECK (full_name ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'),
  default_branch text NOT NULL CHECK (length(default_branch) BETWEEN 1 AND 255),
  added_by uuid REFERENCES users(id) ON DELETE SET NULL,
  added_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, repository_id),
  FOREIGN KEY (org_id, installation_id) REFERENCES github_installations(org_id, installation_id) ON DELETE CASCADE
);
CREATE INDEX project_repositories_installation ON project_repositories(org_id, installation_id);

CREATE TABLE member_github_accounts (
  user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  github_user_id bigint NOT NULL,
  login text NOT NULL,
  linked_at timestamptz NOT NULL DEFAULT now()
);
