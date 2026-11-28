-- When a list parent moves to another channel, or Slack no longer has that message and
-- a new parent is posted, the previous channel and ts stay so a reply under the old
-- message is recognized once and is not turned into a comment.

ALTER TABLE slack_thread_list_rows
    ADD COLUMN retired_channel text
        CHECK (retired_channel IS NULL OR char_length(retired_channel) BETWEEN 1 AND 256),
    ADD COLUMN retired_parent_ts text
        CHECK (retired_parent_ts IS NULL OR char_length(retired_parent_ts) BETWEEN 1 AND 64);
