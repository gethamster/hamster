-- Current conflicting paths are separate from the immutable notices. A clean
-- comparison removes the pair so a later recurrence can notify again.
CREATE TABLE source_change_conflicts (
    first_change uuid NOT NULL REFERENCES source_submissions(id) ON DELETE CASCADE,
    second_change uuid NOT NULL REFERENCES source_submissions(id) ON DELETE CASCADE,
    files text[] NOT NULL,
    PRIMARY KEY (first_change, second_change),
    CHECK (first_change < second_change AND cardinality(files) > 0)
);

CREATE INDEX source_change_conflicts_second_idx ON source_change_conflicts(second_change);
