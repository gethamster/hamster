-- Expand the existing specialist catalog without changing stored sessions.
ALTER TABLE intelligence_specialists
 DROP CONSTRAINT intelligence_specialists_specialist_check;
ALTER TABLE intelligence_specialists
 ADD CONSTRAINT intelligence_specialists_specialist_check
 CHECK (specialist IN ('researcher','product-author','architect','planner',
  'delivery-steward','knowledge-curator','signals-investigator')) NOT VALID;
