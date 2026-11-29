-- FIX-306 (D-524): where a sandbox's home is, so that a start only goes to a runner that sees it.
-- Written when a boot reports `running`. All NULL: no home worth keeping is known, any runner may
-- start the sandbox.
ALTER TABLE sandboxes
    ADD COLUMN home_backend   text,
    -- Kubernetes only: the sandbox namespace and its uid, as the runner registered them.
    ADD COLUMN home_location  text,
    -- The runner of the last boot that ran. No foreign key: removing a runner must not make its
    -- homes look like nobody's, which would start those agents on empty ones.
    ADD COLUMN home_runner_id uuid;

-- Backfill. A sandbox that has run (`last_active_at`) and still names its runner has its home
-- there. A Kubernetes runner's `home_location` follows when it next registers. Where a lost
-- runner's name was already cleared, which runner holds the home is not known, and nothing is
-- recorded.
UPDATE sandboxes s SET home_backend = r.backend, home_runner_id = r.id
  FROM runners r
 WHERE r.id = s.runner_id AND r.backend IS NOT NULL AND s.last_active_at IS NOT NULL;
