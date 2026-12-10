-- Additive hot-path B-tree indexes for team_work, team_questions,
-- knowledge_file_publications, team_messages, and team_message_recipients.

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_work_project_updated
    ON team_work (project_id, updated_at DESC);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_questions_respondent_waiting
    ON team_questions (respondent_id, thread_id)
    WHERE answer IS NULL AND wait_for_answer;

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX knowledge_file_publications_project_created
    ON knowledge_file_publications (project_id, created_at DESC);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_messages_org_created_id
    ON team_messages (org_id, created_at DESC, id DESC);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_message_recipients_recipient_state_message
    ON team_message_recipients (recipient_id, state, message_id);
