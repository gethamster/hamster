-- Media: one stored image or short video with a caption, attached to threads, changes and
-- releases (accepted decision 622a0587, "Media on threads, changes and releases").
--
-- The bytes live in the knowledge object store under media/<org>/<project>/<id>; object
-- and preview_object pin the exact ObjectRef versions and stay NULL until the upload
-- finishes. An item lives while any attachment lives: when the last attachment is
-- removed the item becomes 'deleted' at once and the sweeper deletes its object versions
-- (swept_at). expires_at is when the sweeper deletes an item nobody attached: an upload
-- that never finished (1 hour) or a finished item without an attachment (24 hours). It
-- is NULL while any attachment lives.
CREATE TABLE media (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES organizations(id),
  project_id uuid NOT NULL REFERENCES projects(id),
  uploader_id uuid NOT NULL REFERENCES users(id),
  kind text NOT NULL CHECK (kind IN ('image','video')),
  media_type text NOT NULL CHECK (media_type IN ('image/png','image/jpeg','image/webp','image/gif','video/mp4','video/webm')),
  size bigint NOT NULL CHECK (size >= 1),
  sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  width bigint CHECK (width BETWEEN 1 AND 8000),
  height bigint CHECK (height BETWEEN 1 AND 8000),
  caption text NOT NULL CHECK (char_length(caption) BETWEEN 1 AND 200),
  object jsonb,
  preview_object jsonb,
  poster_id uuid REFERENCES media(id),
  state text NOT NULL DEFAULT 'uploading' CHECK (state IN ('uploading','ready','deleted')),
  created_at timestamptz NOT NULL DEFAULT now(),
  ready_at timestamptz,
  expires_at timestamptz,
  deleted_at timestamptz,
  swept_at timestamptz,
  CHECK ((kind = 'image' AND media_type LIKE 'image/%' AND size <= 10485760)
      OR (kind = 'video' AND media_type LIKE 'video/%' AND size <= 52428800)),
  CHECK (state <> 'ready' OR (object IS NOT NULL AND ready_at IS NOT NULL)),
  CHECK ((state = 'deleted') = (deleted_at IS NOT NULL)),
  CHECK (swept_at IS NULL OR state = 'deleted'),
  CHECK (poster_id IS NULL OR poster_id <> id)
);
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX media_expiry ON media (expires_at) WHERE expires_at IS NOT NULL AND state <> 'deleted';
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX media_unswept ON media (deleted_at) WHERE state = 'deleted' AND swept_at IS NULL;

-- Where an item shows. One item has many attachments and is never copied per target.
-- target_id is the thread id, the change id (submission:<id> or github:<repository>:<number>)
-- or the Releases build id. removed_at marks a detached row; at most one live row joins
-- an item to a target. head_sha is the change's head when the item was attached to it;
-- generation and walkthrough_index keep a walkthrough item's place.
CREATE TABLE media_attachments (
  id uuid PRIMARY KEY,
  media_id uuid NOT NULL REFERENCES media(id),
  target_kind text NOT NULL CHECK (target_kind IN ('thread','change','release')),
  target_id text NOT NULL CHECK (octet_length(target_id) BETWEEN 1 AND 128),
  side text CHECK (side IN ('before','after')),
  pair text CHECK (pair ~ '^[a-z0-9][a-z0-9-]{0,39}$'),
  source text NOT NULL CHECK (source IN ('upload','walkthrough','local','composer')),
  generation bigint,
  walkthrough_index bigint CHECK (walkthrough_index BETWEEN 0 AND 7),
  head_sha text CHECK (head_sha ~ '^[0-9a-f]{40}([0-9a-f]{24})?$'),
  attached_by uuid NOT NULL REFERENCES users(id),
  attached_at timestamptz NOT NULL DEFAULT now(),
  removed_by uuid REFERENCES users(id),
  removed_at timestamptz,
  CHECK ((removed_at IS NULL) = (removed_by IS NULL)),
  CHECK (head_sha IS NULL OR target_kind = 'change')
);
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX media_attachments_live ON media_attachments (media_id, target_kind, target_id) WHERE removed_at IS NULL;
-- A target's media in timeline order.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX media_attachments_target ON media_attachments (target_kind, target_id, attached_at, id) WHERE removed_at IS NULL;

-- Member-scoped media links (accepted decision 622a0587, section 5.2): a link to one media
-- item's rendition, issued to one member through one connection grant, lasting at most 24
-- hours. The link is /m/<mediaId>/<rendition>/<expires>/<signature>; it carries neither
-- the member nor the grant, so this record keeps them. The signature is an HMAC-SHA256
-- over the item, rendition, expiry, member, grant and key version under a key Studio
-- derives from its instance secret. Only its SHA-256 is stored, so the table alone yields
-- no working link. Every fetch checks the member's access, the grant, the item and the
-- expiry again. The media sweeper deletes records a day after they expire.
CREATE TABLE media_links (
  id uuid PRIMARY KEY,
  signature_sha256 text NOT NULL UNIQUE CHECK (signature_sha256 ~ '^[0-9a-f]{64}$'),
  media_id uuid NOT NULL REFERENCES media(id) ON DELETE CASCADE,
  rendition text NOT NULL CHECK (rendition IN ('original','preview')),
  member_id uuid NOT NULL REFERENCES users(id),
  grant_id uuid NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
  key_version bigint NOT NULL CHECK (key_version >= 1),
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (expires_at > created_at AND expires_at <= created_at + interval '24 hours')
);
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX media_links_expiry ON media_links (expires_at);
