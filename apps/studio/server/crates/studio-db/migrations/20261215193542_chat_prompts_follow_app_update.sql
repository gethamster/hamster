-- A chat app update saves a new install in place of the old one (`chat::setup::swap`), in one
-- transaction: the old install's revoked_at equals the new one's created_at. The update moved
-- links and asks but not open prompt cards, so a button on a card posted before the update
-- matched nothing and told its own asker that the question asks someone else. Move each open
-- card still on a replaced install to the live install that replaced it, along the same chain
-- of same-workspace updates. A card whose item the live install already holds stays where it is.
WITH RECURSIVE chain(old_id, new_id) AS (
    SELECT o.id, n.id
    FROM chat_installs o
    JOIN chat_installs n
      ON n.org_id = o.org_id AND n.provider = o.provider AND n.workspace_id = o.workspace_id
     AND n.created_at = o.revoked_at AND n.id <> o.id
    UNION
    SELECT c.old_id, n.id
    FROM chain c
    JOIN chat_installs m ON m.id = c.new_id
    JOIN chat_installs n
      ON n.org_id = m.org_id AND n.provider = m.provider AND n.workspace_id = m.workspace_id
     AND n.created_at = m.revoked_at AND n.id <> m.id
),
moved AS (
    SELECT DISTINCT ON (a.id, p.external_user_id, p.kind, p.target_id, p.request_id)
        p.id, a.id AS install_id
    FROM chat_prompts p
    JOIN chain c ON c.old_id = p.install_id
    JOIN chat_installs a ON a.id = c.new_id AND a.revoked_at IS NULL
    WHERE p.state = 'open'
      AND NOT EXISTS (
        SELECT 1 FROM chat_prompts q
        WHERE q.install_id = a.id AND q.external_user_id = p.external_user_id AND q.kind = p.kind
          AND q.target_id IS NOT DISTINCT FROM p.target_id
          AND q.request_id IS NOT DISTINCT FROM p.request_id
      )
    ORDER BY a.id, p.external_user_id, p.kind, p.target_id, p.request_id, p.created_at DESC
)
UPDATE chat_prompts p SET install_id = moved.install_id
FROM moved
WHERE p.id = moved.id;
