-- Where a private link offer was made: the conversation and thread of the message others could
-- read. An earlier offer to the same person in the same place means that thread already has its
-- public line. NULL for every other offer: a direct message, a button click, a command or any
-- other prompt, and offers an older Studio wrote.
-- `chat_link_offers_user` serves the lookup and the daily prune removes the ids with the offer.
ALTER TABLE chat_link_offers
    ADD COLUMN conversation_id text CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    ADD COLUMN thread_id text CHECK (char_length(thread_id) BETWEEN 1 AND 512);
