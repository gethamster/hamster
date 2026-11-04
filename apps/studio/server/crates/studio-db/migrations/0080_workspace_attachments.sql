-- Files a member attaches to a thread message or to a new thread's opening
-- message. A file is uploaded when it is attached, before its message (and,
-- on the new-thread page, its thread) exists, so thread_id and message_id stay
-- NULL until the message or thread create command links it. Until then the
-- file is readable only by its uploader. The bytes live in the knowledge
-- object store; object is that ObjectRef.
CREATE TABLE workspace_attachments (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES organizations(id),
  thread_id uuid REFERENCES workspace_threads(id),
  uploader_id uuid NOT NULL REFERENCES users(id),
  message_id uuid REFERENCES workspace_messages(id),
  name text NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 255),
  media_type text NOT NULL CHECK (media_type IN ('image/png','image/jpeg','image/gif','image/webp','application/pdf','text/plain','text/markdown','text/csv','application/json')),
  size bigint NOT NULL CHECK (size BETWEEN 1 AND 1048576),
  object jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (message_id IS NULL OR thread_id IS NOT NULL)
);
CREATE INDEX workspace_attachments_thread ON workspace_attachments (thread_id, created_at, id);
