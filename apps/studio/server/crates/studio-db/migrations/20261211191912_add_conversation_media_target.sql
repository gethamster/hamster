-- Additive: widen media_attachments target_kind and source CHECK constraints so Chief can
-- attach interactive HTML prototypes to its own conversation (target_kind 'conversation',
-- source 'chief') as well as threads. All existing rows already satisfy the expanded sets.
ALTER TABLE media_attachments DROP CONSTRAINT media_attachments_target_kind_check;
ALTER TABLE media_attachments ADD CONSTRAINT media_attachments_target_kind_check
  CHECK (target_kind IN ('thread', 'change', 'release', 'conversation')) NOT VALID;

ALTER TABLE media_attachments DROP CONSTRAINT media_attachments_source_check;
ALTER TABLE media_attachments ADD CONSTRAINT media_attachments_source_check
  CHECK (source IN ('upload', 'walkthrough', 'local', 'composer', 'chief')) NOT VALID;
