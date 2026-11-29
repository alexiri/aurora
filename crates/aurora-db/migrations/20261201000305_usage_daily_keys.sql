-- FIX-307: usage per key.
--
-- `usage_daily` stays as it is: its sums per (workspace, agent, day, model) do not change, and an older
-- API keeps writing it during an upgrade. `usage_daily_keys` holds, beside it, the part of those counters
-- whose LLM key is known, written by the same statements. What the ledger holds beyond it (everything
-- counted before this migration, and turns that recorded no key) has no key. No backfill: the ledger
-- outlives the turns, so only a part of it could be attributed.
-- Like the ledger: no FKs (it outlives the key, the agent and the workspace). Forward-only.

-- A key id as `turns.usage` and `turns.model_basis` hold it, else null: a bad value never fails a turn's end.
CREATE FUNCTION usage_key(v text) RETURNS uuid
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN v ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN v::uuid END
$$;

CREATE TABLE usage_daily_keys (
    org_id             uuid   NOT NULL,
    workspace_id       uuid   NOT NULL,
    agent_id           uuid   NOT NULL,
    day                date   NOT NULL,
    provider           text   NULL,
    endpoint_id        text   NULL,
    model              text   NULL,
    secret_id          uuid   NOT NULL,
    turns              bigint NOT NULL DEFAULT 0,
    turn_seconds       bigint NOT NULL DEFAULT 0,
    input_tokens       bigint NOT NULL DEFAULT 0,
    output_tokens      bigint NOT NULL DEFAULT 0,
    cache_read_tokens  bigint NOT NULL DEFAULT 0,
    cache_write_tokens bigint NOT NULL DEFAULT 0,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    UNIQUE NULLS NOT DISTINCT (workspace_id, agent_id, day, provider, endpoint_id, model, secret_id)
);
CREATE INDEX usage_daily_keys_workspace_day_idx ON usage_daily_keys (workspace_id, day);
CREATE INDEX usage_daily_keys_org_day_idx ON usage_daily_keys (org_id, day);
CREATE INDEX usage_daily_keys_day_idx ON usage_daily_keys (day);
