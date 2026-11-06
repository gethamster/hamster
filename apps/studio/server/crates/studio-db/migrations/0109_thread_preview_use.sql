-- Thread previews. `preview_ports` are the app ports a generation's agent declared
-- with `team.preview`; a preview authorization admits only these. Each authorization
-- with a port stamps `last_preview_at`, and a suspension the agent asks for is held
-- while that is under 10 minutes old. `preview_hold_started_at` marks the first held
-- request, so one hold lasts at most 60 minutes.
ALTER TABLE team_delivery_bindings
    ADD COLUMN preview_ports bigint[] NOT NULL DEFAULT '{}';

ALTER TABLE team_delivery_environments
    ADD COLUMN last_preview_at timestamptz,
    ADD COLUMN preview_hold_started_at timestamptz;
