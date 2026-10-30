-- Validate 0004's native Vertex constraints in their own transaction.
ALTER TABLE model_connections VALIDATE CONSTRAINT model_connections_provider_check;
ALTER TABLE model_connections VALIDATE CONSTRAINT native_vertex_platform_owner;
ALTER TABLE model_connections VALIDATE CONSTRAINT model_connection_active_state;
ALTER TABLE model_call_permits VALIDATE CONSTRAINT model_call_permits_provider_check;
ALTER TABLE model_call_permits VALIDATE CONSTRAINT native_vertex_accounting;
