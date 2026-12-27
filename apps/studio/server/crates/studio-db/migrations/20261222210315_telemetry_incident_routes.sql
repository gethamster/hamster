-- Who hears about the incidents of one service: a list of
-- {"service": text, "people": [user id], "channel": boolean}. The matching route decides alone who
-- is told. Empty means no route. Additive: an older Studio saves the row without this column and
-- keeps its value.
ALTER TABLE telemetry_incident_destinations
    ADD COLUMN routes jsonb NOT NULL DEFAULT '[]'::jsonb;
