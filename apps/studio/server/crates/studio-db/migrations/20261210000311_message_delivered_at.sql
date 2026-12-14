-- When a teammate's message first reached one of the recipient's clients: read over MCP
-- (`messages` or `messages/<id>`), delivered by their webhook or chat, or counted in the
-- notice `read /` gives at session start. `read /` counts only messages still pending and
-- never delivered. Delivered is not answered: `state` and `responded_at` are unchanged.
-- Additive: an older Studio never reads it. Messages sent before this column existed are
-- filled by Studio at startup (`team_messages::delivery::backfill`), not here.
ALTER TABLE team_message_recipients
    ADD COLUMN delivered_at timestamptz;
