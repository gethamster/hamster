-- Tier 1 "addressee check" (features/slack-and-teams-team-bots.md, section 4): one chat_decisions
-- row per unmentioned reply in an ask thread that the decision model judged. It joins the
-- existing ambient_engagement kind. Every existing row has that kind, so the new check is added
-- NOT VALID and needs no table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_kind_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check
    CHECK (kind IN ('ambient_engagement', 'addressee')) NOT VALID;
