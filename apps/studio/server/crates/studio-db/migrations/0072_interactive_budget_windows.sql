-- A conversation's interactive budget is one immutable row per window: when a
-- window ends, the next call opens a new row instead of rewriting the old one.
-- Windows are keyed by their deadline. The table holds one small row per
-- conversation window, so a plain build fits the migration lock timeout; a
-- concurrent build would also deadlock the parallel isolated test schemas.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX model_interactive_budgets_window
    ON model_interactive_budgets (org_id, conversation_id, deadline);
ALTER TABLE model_interactive_budgets
    DROP CONSTRAINT model_interactive_budgets_org_id_conversation_id_key;
