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
