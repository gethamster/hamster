-- A change's short description: plain Markdown that says what changed, why and how it was
-- checked. A member gives it when raising a branch (and replaces it by raising again with a
-- new one); a delivery sandbox's change takes it from the delivery result. NULL: none given.
ALTER TABLE source_submissions
    ADD COLUMN description text;

-- NOT VALID only: the column is new, so every existing row is NULL and satisfies the check.
ALTER TABLE source_submissions
    ADD CONSTRAINT source_submissions_description_check
    CHECK (description IS NULL OR char_length(description) BETWEEN 1 AND 1000) NOT VALID;
