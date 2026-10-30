-- Never install extensions or contact a model provider during migrations.
-- If pgvector is enabled later, an additive migration can re-run this optional setup.
DO $$ DECLARE vector_schema text; BEGIN
 IF EXISTS(SELECT 1 FROM pg_extension WHERE extname='vector') THEN
  SELECT n.nspname INTO vector_schema FROM pg_extension e JOIN pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='vector';
  BEGIN
   EXECUTE format('CREATE TABLE IF NOT EXISTS intelligence_embeddings(resource_id uuid REFERENCES intelligence_records(resource_id), source_version bigint NOT NULL, provider text NOT NULL, model text NOT NULL, embedding %I.vector(1536) NOT NULL, PRIMARY KEY(resource_id,provider,model))',vector_schema);
   ALTER TABLE intelligence_embeddings ADD COLUMN IF NOT EXISTS input_digest TEXT;
   ALTER TABLE intelligence_embeddings ADD COLUMN IF NOT EXISTS indexed_by UUID REFERENCES users(id);
   ALTER TABLE intelligence_embeddings ADD COLUMN IF NOT EXISTS indexed_at TIMESTAMPTZ NOT NULL DEFAULT now();
   EXECUTE format('CREATE INDEX IF NOT EXISTS intelligence_embedding_cosine ON intelligence_embeddings USING hnsw (embedding %I.vector_cosine_ops)',vector_schema);
  EXCEPTION WHEN undefined_object OR feature_not_supported OR insufficient_privilege THEN
   RAISE NOTICE 'Optional vector index unavailable; lexical search remains available.';
  END;
 END IF;
END $$;
