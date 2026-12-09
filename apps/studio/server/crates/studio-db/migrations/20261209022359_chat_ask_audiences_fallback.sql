-- Distinguish closed private-channel audiences (every human participant linked)
-- from fallback audiences (public, oversized, shared, or part-unlinked channels)
-- so cross-project reads can limit non-home projects in fallback channels to
-- projects readable by every active organization member.
ALTER TABLE chat_ask_audiences
    ADD COLUMN fallback boolean NOT NULL DEFAULT true;
