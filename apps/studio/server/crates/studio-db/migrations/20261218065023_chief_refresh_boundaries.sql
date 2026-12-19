-- A paging key belongs to this database, not a Studio process or service credential.
-- No user data is stored here. Restoring the database restores outstanding cursors.
CREATE TABLE project_file_paging (
    singleton boolean PRIMARY KEY CHECK (singleton),
    seal_key text NOT NULL
);
INSERT INTO project_file_paging VALUES (true, gen_random_uuid()::text || gen_random_uuid()::text);
