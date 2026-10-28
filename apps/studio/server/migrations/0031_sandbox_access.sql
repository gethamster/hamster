ALTER TABLE resources DROP CONSTRAINT resources_registered_kind;
ALTER TABLE resources ADD CONSTRAINT resources_registered_kind CHECK(kind IN (
    'organization','business_unit','project','thread','document','conversation',
    'attachment','run','preview','release','finding','knowledge','goal',
    'initiative','measure','memory','skill','sandbox'
));

CREATE TABLE sandbox_access_bindings (
    tenant_id TEXT NOT NULL,
    sandbox_ref TEXT NOT NULL,
    org_id UUID NOT NULL,
    project_id UUID,
    conversation_id UUID NOT NULL,
    resource_id UUID NOT NULL,
    creation_operation UUID NOT NULL,
    PRIMARY KEY (tenant_id, sandbox_ref),
    UNIQUE (org_id, resource_id),
    FOREIGN KEY (org_id, resource_id) REFERENCES resources(org_id, id),
    FOREIGN KEY (org_id, conversation_id) REFERENCES resources(org_id, id),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id)
);
