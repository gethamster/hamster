-- Existing clarification questions retain their waiting behavior.
ALTER TABLE team_questions ADD COLUMN wait_for_answer boolean NOT NULL DEFAULT true;
