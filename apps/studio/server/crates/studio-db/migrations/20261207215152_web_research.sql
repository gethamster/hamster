-- Web research.
CREATE TABLE web_search_settings (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    secret_owner uuid NOT NULL,
    provider text NOT NULL DEFAULT 'auto' CHECK (provider IN ('auto','off','brave','tavily','exa','searxng','builtin')),
    server_url text,
    secret_ref text
);
CREATE TABLE web_research_urls (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
    url text NOT NULL,
    url_hash bytea NOT NULL,
    source text NOT NULL CHECK (source IN ('member','search','page')),
    retrieved_at timestamptz,
    title text,
    PRIMARY KEY (conversation_id, url_hash)
);
CREATE TABLE web_research_usage (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
    ask_id text NOT NULL,
    searches bigint NOT NULL DEFAULT 0 CHECK (searches BETWEEN 0 AND 20),
    fetches bigint NOT NULL DEFAULT 0 CHECK (fetches BETWEEN 0 AND 40),
    PRIMARY KEY (conversation_id, ask_id)
);
