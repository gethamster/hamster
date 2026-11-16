-- The built-in coding session runs inside the agent on the hosted model (harness `native`).
-- Its model calls are a separate budget class (`coding`): its own window per thread
-- conversation, and its own call count in the instance's aggregate window.

-- Every existing row holds one of the three earlier values, so the wider check holds for
-- them without validation.
ALTER TABLE team_coding_attempts DROP CONSTRAINT team_coding_attempts_harness_check;
ALTER TABLE team_coding_attempts ADD CONSTRAINT team_coding_attempts_harness_check CHECK (harness IN ('claude','codex','cursor','native')) NOT VALID;

-- A conversation's window and a coding window for the same conversation are separate rows.
-- Existing rows are conversation windows. A coding window allows more calls (up to 1000);
-- every existing row has at most 100, so the wider check holds for them.
ALTER TABLE model_interactive_budgets ADD COLUMN class text NOT NULL DEFAULT 'conversation';
ALTER TABLE model_interactive_budgets ADD CONSTRAINT model_interactive_budgets_class_check CHECK (class IN ('conversation','coding')) NOT VALID;
ALTER TABLE model_interactive_budgets DROP CONSTRAINT model_interactive_budgets_max_calls_check;
ALTER TABLE model_interactive_budgets ADD CONSTRAINT model_interactive_budgets_max_calls_check CHECK (max_calls >= 1 AND max_calls <= 1000) NOT VALID;

-- A permit's class decides which count of its aggregate window it charges. Existing
-- permits are conversation calls.
ALTER TABLE model_call_permits ADD COLUMN class text NOT NULL DEFAULT 'conversation';
ALTER TABLE model_call_permits ADD CONSTRAINT model_call_permits_class_check CHECK (class IN ('conversation','coding')) NOT VALID;

-- The coding call limit of an aggregate window, fixed when the window opens, as its other
-- limits are. NULL on windows opened before this release: the current policy applies.
ALTER TABLE model_aggregate_budgets ADD COLUMN coding_max_calls bigint;
ALTER TABLE model_aggregate_budgets ADD CONSTRAINT model_aggregate_budgets_coding_max_calls_check CHECK (coding_max_calls >= 1 AND coding_max_calls <= 10000) NOT VALID;

-- The `hostedCoding` value Studio last sent for a thread environment. The owner carries it
-- into a running sandbox only on a provider refresh, so Studio raises provider_revision
-- when it changes. Existing environments start false: an installation without the hosted
-- transport refreshes nothing, and one with it refreshes each live environment once.
ALTER TABLE team_delivery_environments ADD COLUMN hosted_coding boolean NOT NULL DEFAULT false;
