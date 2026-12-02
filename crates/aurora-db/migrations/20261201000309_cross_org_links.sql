-- P6-XORG-1 (D-543, D-549, C-1248..C-1251, SEC-190): agent links across organizations.
--
-- The switch itself is `organizations.settings.agent_links_cross_org` (JSON settings, validated
-- by the API; no column). Two derived values are kept beside it so the task paths, which hold a
-- connection and no application state, can decide without the instance governance:
--
-- * `organizations.llm_reach`: the organization's effective LLM governance reduced to what the
--   governance gate compares: `{ "<endpoint id>": ["organization", "workspace"] }` for every
--   endpoint the organization permits, with its effective key scopes. Written by the `08 §11.2`
--   re-evaluation (governance change, instance change) and when a link is created or the setting
--   changes. `NULL` = never computed: the gate then fails closed.
-- * `agent_links.paused_reason`: why a cross-organization link is paused right now (`NULL` =
--   active; a same-organization link is never paused). The task checks do not read it (they
--   decide live); it makes the pause and resume audit rows happen once per transition.

ALTER TABLE organizations ADD COLUMN llm_reach jsonb;

ALTER TABLE agent_links ADD COLUMN paused_reason text
    CHECK (paused_reason IN ('setting_off', 'not_partner', 'governance_gate'));

-- (P6-XORG-1 security review) An approval's card climbs the chain (FIX-288) only through tasks
-- that may still carry something across: the walk never passes a task between agents of two
-- organizations that is no longer live (queued, open, waiting). Inside one organization it walks
-- as before (FIX-288 unchanged). Whether a live task between two organizations may carry
-- anything now is the service's one check (`card_home_checked`), never decided here.
CREATE OR REPLACE FUNCTION peer_task_card_home(task uuid, max_depth integer) RETURNS uuid
LANGUAGE sql STABLE AS $$
    WITH RECURSIVE up (requester, origin, depth) AS (
        SELECT t.requester_user_id, t.origin_conversation_id, 1
          FROM peer_tasks t WHERE t.id = task
        UNION ALL
        SELECT up.requester, p.origin_conversation_id, up.depth + 1
          FROM up JOIN peer_tasks p ON p.task_conversation_id = up.origin
         WHERE p.requester_user_id = up.requester AND up.depth <= max_depth
           AND (p.status IN ('queued', 'open', 'waiting')
                OR (SELECT f.org_id FROM agents f WHERE f.id = p.from_agent_id)
                 = (SELECT r.org_id FROM agents r WHERE r.id = p.to_agent_id))
    ),
    walked AS (
        SELECT requester, origin FROM up
         ORDER BY CASE WHEN (SELECT max(depth) FROM up) > max_depth THEN depth ELSE -depth END
         LIMIT 1
    )
    SELECT CASE
        WHEN w.origin = own.origin THEN own.origin
        WHEN EXISTS (
            SELECT 1 FROM conversations c
              JOIN effective_workspace_access a
                ON a.workspace_id = c.workspace_id AND a.user_id = w.requester
             WHERE c.id = w.origin
        ) THEN w.origin
        ELSE own.origin
    END
      FROM walked w, up own
     WHERE own.depth = 1
$$;

-- A pause or a resume changes the peers an agent's home lists (a paused link is not offered).
DROP TRIGGER agent_links_home_bump_upd ON agent_links;
CREATE TRIGGER agent_links_home_bump_upd AFTER UPDATE OF policy_a, policy_b, paused_reason ON agent_links
    FOR EACH ROW EXECUTE FUNCTION trg_agent_links_home_bump();
