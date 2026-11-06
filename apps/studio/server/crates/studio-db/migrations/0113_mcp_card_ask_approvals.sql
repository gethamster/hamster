-- A finished thread's card also mints a one-time approval for `ask_for_changes`, the
-- person's own message to the thread's Chief: bound to the thread (`change_id`
-- `thread:<id>`) at no commit (`head_sha` ''). New rows are checked now; the existing ones
-- already fit.
ALTER TABLE mcp_card_approvals DROP CONSTRAINT mcp_card_approvals_action_check;

ALTER TABLE mcp_card_approvals
    ADD CONSTRAINT mcp_card_approvals_action_check
    CHECK (action IN ('submit_change', 'approve_change', 'ask_for_changes')) NOT VALID;
