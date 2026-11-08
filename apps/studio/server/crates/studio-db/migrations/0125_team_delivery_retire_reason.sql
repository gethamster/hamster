-- Why Studio asked the lifecycle owner to retire a thread environment whose sandbox
-- still serves (the idle backstop's `no_checkpoint`). Its phase stays the owner's
-- observation; `minion::desired` retires any environment with a reason.
ALTER TABLE team_delivery_environments ADD COLUMN retire_reason text;
