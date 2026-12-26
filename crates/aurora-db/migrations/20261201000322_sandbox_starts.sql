-- One row per boot of an agent's computer: how long each phase of the start took and how the
-- start ended. Kept 30 days. No foreign keys to sandboxes or agents: the starts of a deleted
-- agent still count towards its runner's numbers.
CREATE TABLE sandbox_starts (
    boot_id      uuid PRIMARY KEY,
    runner_id    uuid NOT NULL REFERENCES runners (id) ON DELETE CASCADE,
    sandbox_id   uuid NOT NULL,
    agent_id     uuid NOT NULL,
    backend      text NOT NULL,
    first_boot   boolean NOT NULL,
    claimed_at   timestamptz NOT NULL,
    phases       jsonb NOT NULL,
    outcome      text CHECK (outcome IN ('ready', 'failed', 'stopped')),
    failure_code text,
    finished_at  timestamptz
);

CREATE INDEX sandbox_starts_runner_claimed_idx ON sandbox_starts (runner_id, claimed_at);
