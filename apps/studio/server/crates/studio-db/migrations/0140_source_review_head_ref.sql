-- The head branch of a GitHub pull request, recorded when Studio merges it. A delivery
-- thread names its pull request's branch for itself (`system/<first 8 characters of the
-- thread id>-<slug>`), so Studio can tell from stored state that a thread's pull request
-- is merged, without reading GitHub: a thread whose session failed then reads as merged
-- (`team_work/attention.rs`). NULL for an operation merged before this migration and for
-- a pull request from a fork, whose branch name says nothing about a thread.
-- An older Studio still running during the deploy does not read or write the column.
ALTER TABLE source_review_operations ADD COLUMN head_ref text;
