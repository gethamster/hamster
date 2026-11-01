CREATE TABLE intelligence_records (
 resource_id UUID PRIMARY KEY REFERENCES resources(id),
 title TEXT NOT NULL CHECK(length(title) BETWEEN 1 AND 240),
 body TEXT NOT NULL CHECK(length(body)<=32000),
 source_resource_id UUID REFERENCES resources(id),
 source_version BIGINT,
 supersedes_id UUID REFERENCES intelligence_records(resource_id),
 tombstoned_at TIMESTAMPTZ,
 search TSVECTOR GENERATED ALWAYS AS (to_tsvector('english',title || ' ' || body)) STORED,
 CHECK((source_resource_id IS NULL)=(source_version IS NULL))
);
CREATE INDEX intelligence_search ON intelligence_records USING GIN(search);
CREATE TABLE intelligence_edges (
 from_id UUID REFERENCES intelligence_records(resource_id),
 to_id UUID REFERENCES resources(id),
 relation TEXT NOT NULL CHECK(length(relation) BETWEEN 1 AND 80),
 source_version BIGINT,
 actor_id UUID NOT NULL REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(from_id,to_id,relation), CHECK(from_id<>to_id)
);
CREATE INDEX intelligence_edge_target ON intelligence_edges(to_id);
CREATE TABLE intelligence_memory (
 resource_id UUID PRIMARY KEY REFERENCES intelligence_records(resource_id),
 owner_id UUID NOT NULL REFERENCES users(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 key TEXT NOT NULL CHECK(length(key) BETWEEN 1 AND 200),
 origin TEXT NOT NULL CHECK(origin IN ('explicit','inferred')),
 UNIQUE(org_id,owner_id,key)
);
CREATE TABLE intelligence_goal_evidence (
 id UUID PRIMARY KEY,
 goal_id UUID NOT NULL REFERENCES intelligence_records(resource_id),
 source_id UUID NOT NULL REFERENCES resources(id),
 source_version BIGINT NOT NULL,
 body TEXT NOT NULL CHECK(length(body) BETWEEN 1 AND 8000),
 actor_id UUID NOT NULL REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- Embedding infrastructure is replaceable and never required for lexical recall.
-- Do not install an extension or contact a provider during a schema migration.
DO $$ DECLARE vector_schema text; BEGIN
 IF EXISTS(SELECT 1 FROM pg_extension WHERE extname='vector') THEN
  SELECT n.nspname INTO vector_schema FROM pg_extension e JOIN pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='vector';
  BEGIN
   EXECUTE format('CREATE TABLE intelligence_embeddings(resource_id uuid REFERENCES intelligence_records(resource_id), source_version bigint NOT NULL, provider text NOT NULL, model text NOT NULL, embedding %I.vector(1536) NOT NULL, PRIMARY KEY(resource_id,provider,model))',vector_schema);
   EXECUTE format('CREATE INDEX intelligence_embedding_cosine ON intelligence_embeddings USING hnsw (embedding %I.vector_cosine_ops)',vector_schema);
  EXCEPTION WHEN undefined_object OR feature_not_supported OR insufficient_privilege THEN
   RAISE NOTICE 'Optional vector index unavailable; lexical search remains available.';
  END;
 END IF;
END $$;
