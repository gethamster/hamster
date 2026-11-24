-- The live delivery status card in a chat thread that started work
-- (chat/notice.rs). One JSON object per origin thread: the card's message id
-- (`ts`), the stages it showed with their times (`timeline`), the last edit
-- (`edited`), and the notice keys already handled (`seen`), so one event that
-- several subscriptions report is posted once. NULL until the first notice.
ALTER TABLE intelligence_channel_threads
    ADD COLUMN notice_card jsonb;

-- The column is new, so every row is NULL and satisfies the check: NOT VALID
-- skips a scan that cannot fail.
ALTER TABLE intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_notice_card_check
        CHECK (pg_column_size(notice_card) <= 8192) NOT VALID;
