-- P6-MIX-1 (D-468, D-528, C-1207): an agent's model sizes name a key and a model.
--
-- `agents.model_roles` v2 = { large?, medium?, small? }, each { secret_id, model } (08 §Model roles).
-- The v1 shape `{ endpoint_id, large?, medium?, small? }` is rewritten in this transaction with the key
-- the gateway would have injected for the agent on that endpoint: one of the agent's granted LLM keys
-- on it (of the agent's own organization, organization- or own-workspace-scoped), an active one first
-- (the gateway never injects another: a revoked key must not take the sizes that worked on a live
-- one), then workspace scope before organization scope, then oldest. With no active key, one of the
-- others is taken and dropped with a notice at the next turn. A row with no granted key there becomes
-- null: its roles could never apply. `subagent_model` and its CHECK are unchanged: subagents use a size,
-- and so that size's key.

ALTER TABLE agents DROP CONSTRAINT agents_model_roles_check;

UPDATE agents a
SET model_roles = (
    SELECT NULLIF(jsonb_strip_nulls(jsonb_build_object(
               'large', CASE WHEN a.model_roles ->> 'large' IS NOT NULL THEN
                   jsonb_build_object('secret_id', s.id::text, 'model', a.model_roles ->> 'large') END,
               'medium', CASE WHEN a.model_roles ->> 'medium' IS NOT NULL THEN
                   jsonb_build_object('secret_id', s.id::text, 'model', a.model_roles ->> 'medium') END,
               'small', CASE WHEN a.model_roles ->> 'small' IS NOT NULL THEN
                   jsonb_build_object('secret_id', s.id::text, 'model', a.model_roles ->> 'small') END
           )), '{}'::jsonb)
    FROM secrets s
    JOIN grants g ON g.secret_id = s.id AND g.agent_id = a.id
    WHERE s.kind = 'llm' AND s.org_id = a.org_id
      AND (s.workspace_id IS NULL OR s.workspace_id = a.workspace_id)
      AND s.llm_endpoint_id = a.model_roles ->> 'endpoint_id'
    ORDER BY (s.status <> 'active'), (s.workspace_id IS NULL), s.created_at, s.id
    LIMIT 1
)
WHERE a.model_roles IS NOT NULL;

-- Every comparison is coalesced: a CHECK passes on NULL. CASE keeps `-` off a non-object.
ALTER TABLE agents
    ADD CONSTRAINT agents_model_roles_check CHECK (
        model_roles IS NULL OR CASE WHEN jsonb_typeof(model_roles) <> 'object' THEN false ELSE
            model_roles <> '{}'::jsonb
            AND (model_roles - 'large' - 'medium' - 'small') = '{}'::jsonb
            AND CASE
                WHEN NOT model_roles ? 'large' THEN true
                WHEN jsonb_typeof(model_roles -> 'large') <> 'object' THEN false
                ELSE ((model_roles -> 'large') - 'secret_id' - 'model') = '{}'::jsonb
                    AND coalesce(jsonb_typeof(model_roles -> 'large' -> 'secret_id') = 'string', false)
                    AND coalesce(model_roles -> 'large' ->> 'secret_id'
                        ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$', false)
                    AND coalesce(jsonb_typeof(model_roles -> 'large' -> 'model') = 'string', false)
                    AND coalesce(model_roles -> 'large' ->> 'model' ~ '^[A-Za-z0-9._:/@-]{1,200}$', false)
                END
            AND CASE
                WHEN NOT model_roles ? 'medium' THEN true
                WHEN jsonb_typeof(model_roles -> 'medium') <> 'object' THEN false
                ELSE ((model_roles -> 'medium') - 'secret_id' - 'model') = '{}'::jsonb
                    AND coalesce(jsonb_typeof(model_roles -> 'medium' -> 'secret_id') = 'string', false)
                    AND coalesce(model_roles -> 'medium' ->> 'secret_id'
                        ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$', false)
                    AND coalesce(jsonb_typeof(model_roles -> 'medium' -> 'model') = 'string', false)
                    AND coalesce(model_roles -> 'medium' ->> 'model' ~ '^[A-Za-z0-9._:/@-]{1,200}$', false)
                END
            AND CASE
                WHEN NOT model_roles ? 'small' THEN true
                WHEN jsonb_typeof(model_roles -> 'small') <> 'object' THEN false
                ELSE ((model_roles -> 'small') - 'secret_id' - 'model') = '{}'::jsonb
                    AND coalesce(jsonb_typeof(model_roles -> 'small' -> 'secret_id') = 'string', false)
                    AND coalesce(model_roles -> 'small' ->> 'secret_id'
                        ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$', false)
                    AND coalesce(jsonb_typeof(model_roles -> 'small' -> 'model') = 'string', false)
                    AND coalesce(model_roles -> 'small' ->> 'model' ~ '^[A-Za-z0-9._:/@-]{1,200}$', false)
                END
        END
    );

-- The instructions' Models line (C-884) is a home-sync render input, and the ids in it depend on the
-- agent's LLM keys: which ones it holds, which of them work, and their names, which give the prefixes
-- (C-1208; two keys of one name swap suffixes when one comes or goes). A stale line would have the agent
-- ask for an id that now means another key. So a rename or a status change of an LLM key bumps the
-- agents it is granted to, and a grant of one that comes or goes bumps its agent.
CREATE FUNCTION trg_llm_key_home_bump() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind = 'llm'
       AND (NEW.name IS DISTINCT FROM OLD.name OR NEW.status IS DISTINCT FROM OLD.status) THEN
        UPDATE agents SET home_sync_generation = home_sync_generation + 1
         WHERE id IN (SELECT agent_id FROM grants WHERE secret_id = NEW.id);
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER secrets_llm_key_home_bump AFTER UPDATE OF name, status ON secrets
    FOR EACH ROW EXECUTE FUNCTION trg_llm_key_home_bump();

-- When a deleted key takes its grants with it, its row can no longer be read: only a secret that is
-- still there and is not an LLM key is left out.
CREATE FUNCTION trg_llm_key_grants_home_bump() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') THEN
        IF OLD.secret_id IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM secrets WHERE id = OLD.secret_id AND kind <> 'llm') THEN
            PERFORM home_bump_agent(OLD.agent_id);
        END IF;
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        IF EXISTS (SELECT 1 FROM secrets WHERE id = NEW.secret_id AND kind = 'llm') THEN
            PERFORM home_bump_agent(NEW.agent_id);
        END IF;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER grants_llm_key_home_bump AFTER INSERT OR DELETE OR UPDATE OF agent_id, secret_id ON grants
    FOR EACH ROW EXECUTE FUNCTION trg_llm_key_grants_home_bump();
