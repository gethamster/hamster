-- An installation administrator creates the tenant's own GitHub App from
-- System's manifest; GitHub returns to Studio with the flow's state.
-- Existing rows are link or install flows, which the widened check accepts.
ALTER TABLE github_flows DROP CONSTRAINT github_flows_purpose_check;
ALTER TABLE github_flows ADD CONSTRAINT github_flows_purpose_check
  CHECK (purpose IN ('link','install','app')) NOT VALID;
