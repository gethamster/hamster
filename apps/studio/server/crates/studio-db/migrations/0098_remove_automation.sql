-- Remove the automation subsystem: automation grants and their authorization requests,
-- durable invocations, decisions bound to invocations, routines and their occurrences,
-- and the per-invocation model-call ledger. No live pathway reads or writes them.
-- Conversations that an automation created keep existing; only the column that linked
-- them to a grant goes. They were created isolated, so memory and vocabulary already
-- exclude them without that column.

-- Model permits keep only interactive budgets. Permits charged to an invocation have no
-- remaining owner. Every remaining row has an interactive budget: the dropped check
-- required exactly one of the two, so the replacement constraint holds for existing
-- rows and is added NOT VALID to avoid scanning the table under its lock.
DELETE FROM model_call_permits WHERE invocation_id IS NOT NULL;
ALTER TABLE model_call_permits DROP CONSTRAINT model_call_permits_check;
-- squawk-ignore ban-drop-column
ALTER TABLE model_call_permits DROP COLUMN invocation_id;
ALTER TABLE model_call_permits
    ADD CONSTRAINT model_call_permits_interactive_budget
    CHECK (interactive_budget_id IS NOT NULL) NOT VALID;

-- squawk-ignore ban-drop-column
ALTER TABLE intelligence_outbound_connections DROP COLUMN invocation_id;
-- squawk-ignore ban-drop-column
ALTER TABLE intelligence_connection_requests DROP COLUMN invocation_id, DROP COLUMN decision_id;
-- squawk-ignore ban-drop-column
ALTER TABLE agent_conversations DROP COLUMN automation_grant_id;

-- squawk-ignore ban-drop-table
DROP TABLE intelligence_model_calls;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_routine_occurrences;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_routines;
-- Decisions and invocations reference each other.
ALTER TABLE intelligence_invocations DROP CONSTRAINT intelligence_invocation_dependency;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_decisions;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_invocations;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_automation_requests;
-- squawk-ignore ban-drop-table
DROP TABLE intelligence_automation_grants;

-- Their triggers went with the tables.
DROP FUNCTION preserve_native_budget();
DROP FUNCTION intelligence_decision_immutable();
