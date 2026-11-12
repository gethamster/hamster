-- A GitHub device code a member started stays here, so any Studio pod finishes it
-- and a replaced pod does not lose it. `handle` names the device code where the App
-- is held; the code itself is never stored. A pod claims a due row by moving
-- `next_poll_at` forward, so only one pod asks GitHub at a time.
CREATE TABLE github_device_codes (
    org_id UUID NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    handle TEXT NOT NULL,
    poll_seconds INTEGER NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    next_poll_at TIMESTAMPTZ NOT NULL,
    status TEXT NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting','expired','failed')),
    detail TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (org_id, user_id)
);
