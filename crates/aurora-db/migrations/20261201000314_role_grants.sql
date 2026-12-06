-- P6-GL2-4A (phase 6 roles, D-572, D-573, C-1260, C-1261, SEC-203): role grants and the account's role limit.
--
-- A connection grant may be `mode = 'role'`: `role_id` names a role of the app's active version (not a
-- foreign key, roles live in the manifest) and `ask_changes` is the Ask before changes choice. Both are set
-- if and only if the mode is `role`. `max_role_id` is the widest role an agent may be given on an
-- organization's account; null = no role limit beyond `limit_level`.
ALTER TABLE grants DROP CONSTRAINT grants_mode_check;
ALTER TABLE grants
    ADD CONSTRAINT grants_mode_check CHECK (mode IN ('full', 'custom', 'role')),
    ADD COLUMN role_id text NULL,
    ADD COLUMN ask_changes boolean NULL,
    ADD CONSTRAINT grants_role_ck CHECK (
        (mode = 'role' AND role_id IS NOT NULL AND ask_changes IS NOT NULL)
        OR ((mode IS DISTINCT FROM 'role') AND role_id IS NULL AND ask_changes IS NULL)
    );

-- Why an approval expired when it was not the deadline: an activation that changed the app's tool ids
-- expires every waiting approval of the app's connections (07 §Conversion), and the answer says so.
ALTER TABLE approvals
    ADD COLUMN expired_reason text NULL CHECK (expired_reason IN ('app_updated'));

ALTER TABLE app_connections
    ADD COLUMN max_role_id text NULL,
    ADD CONSTRAINT app_connections_max_role_scope_check
        CHECK (workspace_id IS NULL OR max_role_id IS NULL);
