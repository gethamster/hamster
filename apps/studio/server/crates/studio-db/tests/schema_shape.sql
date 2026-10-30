-- Column position is immaterial; names, types, defaults, constraints and executable
-- definitions must agree. Keep the historical document stores outside the comparison.
WITH relations AS (
    SELECT * FROM pg_class WHERE relnamespace = current_schema()::regnamespace
      AND relname NOT IN ('document_checkpoints','document_connection_grants',
                          'document_updates','knowledge_file_accepted_heads')
), objects AS (
    SELECT json_build_array('relation',relname,relkind,relrowsecurity,relforcerowsecurity)::text AS shape
    FROM relations WHERE relkind IN ('r','p','v','m','S')
    UNION ALL
    SELECT json_build_array('column',c.relname,a.attname,format_type(a.atttypid,a.atttypmod),
           a.attnotnull,a.attidentity,a.attgenerated,pg_get_expr(d.adbin,d.adrelid))::text
    FROM relations c JOIN pg_attribute a ON a.attrelid=c.oid
    LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
    WHERE a.attnum>0 AND NOT a.attisdropped AND c.relkind IN ('r','p','v','m')
      AND NOT (c.relname='agent_conversations' AND a.attname='adam_session_id')
    UNION ALL
    SELECT json_build_array('constraint',c.relname,n.conname,n.contype,
                            pg_get_constraintdef(n.oid))::text
    FROM relations c JOIN pg_constraint n ON n.conrelid=c.oid
    UNION ALL
    SELECT json_build_array('index',c.relname,i.relname,pg_get_indexdef(i.oid))::text
    FROM relations c JOIN pg_index x ON x.indrelid=c.oid JOIN pg_class i ON i.oid=x.indexrelid
    UNION ALL
    SELECT json_build_array('function',p.proname,pg_get_functiondef(p.oid))::text
    FROM pg_proc p WHERE p.pronamespace=current_schema()::regnamespace
    UNION ALL
    SELECT json_build_array('trigger',c.relname,t.tgname,pg_get_triggerdef(t.oid))::text
    FROM relations c JOIN pg_trigger t ON t.tgrelid=c.oid WHERE NOT t.tgisinternal
    UNION ALL
    SELECT json_build_array('policy',tablename,policyname,permissive,roles,cmd,qual,with_check)::text
    FROM pg_policies WHERE schemaname=current_schema()
)
SELECT shape FROM objects ORDER BY shape;
