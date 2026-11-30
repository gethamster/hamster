-- no-transaction
-- HTML pages as media (decision 8ca7f39e, "HTML artifacts as media"): an item may be one
-- HTML page (kind 'html', media type 'text/html') of at most 2 MiB. It is served isolated
-- (an opaque origin in a Studio shell), never in Studio's own origin. Like a video, a page
-- may name a poster: its picture, a ready image item of the same project.
--
-- Three CHECKs change: media_kind_check, media_media_type_check and the combined
-- media_check (kind, type and size, from 0177). Each new rule is wider than the one it
-- replaces, so every existing row already meets it. One transaction swaps them, added NOT
-- VALID so nothing scans the table under its exclusive lock; each VALIDATE then runs in its
-- own transaction, under a lock that lets reads and writes go on. studio_db::migrate sets
-- the session lock_timeout, so a busy table makes a step fail and roll back instead of
-- queueing writers. A rerun after a failed VALIDATE swaps the rules again and goes on.
BEGIN;

ALTER TABLE media DROP CONSTRAINT media_kind_check;
ALTER TABLE media ADD CONSTRAINT media_kind_check
  CHECK (kind IN ('image','video','html')) NOT VALID;

ALTER TABLE media DROP CONSTRAINT media_media_type_check;
ALTER TABLE media ADD CONSTRAINT media_media_type_check
  CHECK (media_type IN ('image/png','image/jpeg','image/webp','image/gif','video/mp4','video/webm','text/html')) NOT VALID;

ALTER TABLE media DROP CONSTRAINT media_check;
ALTER TABLE media ADD CONSTRAINT media_check
  CHECK ((kind = 'image' AND media_type LIKE 'image/%' AND size <= 10485760)
      OR (kind = 'video' AND media_type LIKE 'video/%' AND size <= 52428800)
      OR (kind = 'html' AND media_type = 'text/html' AND size <= 2097152)) NOT VALID;

COMMIT;

ALTER TABLE media VALIDATE CONSTRAINT media_kind_check;
ALTER TABLE media VALIDATE CONSTRAINT media_media_type_check;
ALTER TABLE media VALIDATE CONSTRAINT media_check;
