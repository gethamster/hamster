-- MCP clients may also identify themselves by a Client ID Metadata Document: the client_id is
-- an HTTPS URL, and Studio fetches the JSON document there for the client's name and redirect
-- URLs. A fetched document is kept beside self-registered clients, with the same lapse rules
-- and cap, and `fetched_at` says when Studio last read it. Only document rows have one.
ALTER TABLE agent_oauth_registrations
    ADD COLUMN fetched_at timestamp with time zone,
    DROP CONSTRAINT agent_oauth_registrations_client_id_check,
    -- Every existing row is a `dcr_` registration without `fetched_at`, so it satisfies the
    -- new check. NOT VALID avoids a scan under the lock; new and updated rows are checked.
    ADD CONSTRAINT agent_oauth_registrations_client_id_check CHECK (
        (client_id ~ '^dcr_[A-Za-z0-9_-]{43}$' AND fetched_at IS NULL)
        OR (client_id ~ '^https://' AND char_length(client_id) <= 512 AND fetched_at IS NOT NULL)
    ) NOT VALID;
