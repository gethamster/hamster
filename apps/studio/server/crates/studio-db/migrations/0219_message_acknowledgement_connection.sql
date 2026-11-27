-- Which agent connection acknowledged a message. An empty reply is still the
-- acknowledgement; this only records the connection that sent it. A reply does not.
-- Existing rows are null, so both constraints hold. They stay NOT VALID here;
-- validating them is a later migration.
ALTER TABLE team_message_recipients
    ADD COLUMN acknowledged_connection uuid;

ALTER TABLE team_message_recipients
    ADD CONSTRAINT team_message_recipients_acknowledged_connection_fkey
    FOREIGN KEY (acknowledged_connection) REFERENCES agent_connections(id) ON DELETE SET NULL
    NOT VALID;

ALTER TABLE team_message_recipients
    ADD CONSTRAINT team_message_recipients_acknowledged_connection_check
    CHECK (acknowledged_connection IS NULL OR state = 'acknowledged') NOT VALID;
