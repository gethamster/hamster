-- System has two agents, Chief and a thread's delivery agent; the specialist roles a skill could name are gone.
-- A skill whose current revision was for removed roles only is removed as Studio removes a skill: it is disabled and its history stays.
UPDATE intelligence_skills s
SET disabled_at = coalesce(s.disabled_at, now())
FROM intelligence_skill_revisions v
WHERE v.skill_id = s.resource_id
  AND v.revision = s.current_revision
  AND NOT ('chief' = ANY (v.roles));
-- Every skill row names Chief alone. The roles check and the unused intelligence_specialists table go in a later migration, after no Studio that reads them is running.
UPDATE intelligence_skill_revisions SET roles = ARRAY['chief'] WHERE roles <> ARRAY['chief'];
