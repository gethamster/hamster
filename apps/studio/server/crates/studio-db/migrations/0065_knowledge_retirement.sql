-- ADR 0010: an authorized person can retire accepted guidance (for example a
-- lesson) without a replacement. The receipt records the retirement; the OKF
-- frontmatter remains the effective lifecycle state. Existing receipts are
-- accept/reject, so the wider check is enforced for new rows without a
-- separate validation migration (one migration per change).
ALTER TABLE knowledge_file_acceptances DROP CONSTRAINT knowledge_file_acceptances_action_check;
ALTER TABLE knowledge_file_acceptances ADD CONSTRAINT knowledge_file_acceptances_action_check
    CHECK (action IN ('accept', 'reject', 'retire')) NOT VALID;
