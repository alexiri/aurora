-- FIX-339 (D-562): the gateway's restricted role may set a connection's status (`reauth_required`
-- on `invalid_grant`, or a token it refuses), but the status change fires
-- `trg_connections_home_bump`, which writes `agents`; that role may not, so the whole statement
-- failed. Only this function now runs with its owner's rights (the role that owns the tables):
-- its body is unchanged (the one statement that bumps `home_sync_generation` of the agents
-- granted on the changed connection), a trigger function cannot be called directly, and the role
-- gets no grant. The path is pinned to the schema of the tables, with `pg_temp` last so that no
-- temporary table of a caller can stand in for one of them.
DO $$
BEGIN
    EXECUTE format(
        'ALTER FUNCTION trg_connections_home_bump() SECURITY DEFINER SET search_path = pg_catalog, %I, pg_temp',
        current_schema()
    );
END $$;

REVOKE EXECUTE ON FUNCTION trg_connections_home_bump() FROM PUBLIC;
