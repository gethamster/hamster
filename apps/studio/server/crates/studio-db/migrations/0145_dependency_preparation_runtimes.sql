-- The dependency preparation runtimes of the Studio that started last. While a
-- release replaces Studio, two Studios run and can name different thread images.
-- The one whose runtimes are not recorded here leaves every preparation slot alone,
-- so the two do not replace each other's requests. seen_at is refreshed while that
-- Studio runs; when it stops being refreshed, the Studio that is left takes over.
CREATE TABLE dependency_preparation_runtimes (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    runtimes jsonb NOT NULL,
    studio_started_at timestamptz NOT NULL,
    seen_at timestamptz NOT NULL
);
