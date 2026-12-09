-- P6-LIM-8 (D-593, D-523, C-1277, SEC-206): an idle agent's computer files are removed, the agent
-- kept. Additive only: nullable columns, no rewrite of existing rows, no index (the hourly sweep
-- reads the few thousand sandboxes of an instance).
ALTER TABLE sandboxes
    -- Keep: counts as use for the idle clock (GREATEST with the last boot).
    ADD COLUMN home_kept_at              timestamptz,
    -- The date the files are removed and the two notices already sent for it.
    ADD COLUMN home_removal_due_at       timestamptz,
    ADD COLUMN home_notice_week_at       timestamptz,
    ADD COLUMN home_notice_day_at        timestamptz,
    -- The explicit order (idle: the sweep; requested: a person), until it is carried out. Only an
    -- order lets the runner delete a home; reconcile never infers one.
    ADD COLUMN home_delete_requested_at  timestamptz,
    ADD COLUMN home_delete_reason        text
        CONSTRAINT sandboxes_home_delete_reason_check CHECK (home_delete_reason IN ('idle', 'requested')),
    -- The administrator who asked (no foreign key: the person may be gone by the time it is read).
    ADD COLUMN home_delete_requested_by  uuid,
    -- The claim: a fresh id per claim, so a late or duplicate report is told from the current one.
    ADD COLUMN home_delete_order_id      uuid,
    -- The runner that holds the claim (it may not be the sandbox's last runner: a Kubernetes
    -- runner of the same namespace reaches the home too). No foreign key.
    ADD COLUMN home_delete_runner_id     uuid,
    ADD COLUMN home_delete_refusals      integer NOT NULL DEFAULT 0,
    ADD COLUMN home_delete_retry_at      timestamptz,
    ADD COLUMN home_delete_failed_at     timestamptz,
    ADD COLUMN home_delete_failure       text,
    -- The last removal, kept until the next one (the first turn of every conversation says it once).
    ADD COLUMN home_deleted_at           timestamptz,
    ADD COLUMN home_deleted_reason       text
        CONSTRAINT sandboxes_home_deleted_reason_check CHECK (home_deleted_reason IN ('idle', 'requested')),
    ADD COLUMN home_deleted_idle_days    integer,
    ADD COLUMN home_deleted_by           uuid;

-- The first turn delivered in each conversation after a removal carries one notice: the marker is
-- the removal it has been told about.
ALTER TABLE conversations
    ADD COLUMN home_removed_notice_at    timestamptz;

-- The idle clock counts from when the computer last RAN, not only from when it last started: the
-- time a computer was running is not idle time. Stamped whenever the state leaves `running`
-- (stop, failure, restart, give-up: every path), so no writer of `state` can forget it.
ALTER TABLE sandboxes ADD COLUMN home_stopped_at timestamptz;

CREATE FUNCTION sandboxes_stamp_stopped() RETURNS trigger AS $$
BEGIN
    IF OLD.state = 'running' AND NEW.state IS DISTINCT FROM 'running' THEN
        NEW.home_stopped_at := now();
    END IF;
    RETURN NEW;
END
$$ LANGUAGE plpgsql;

CREATE TRIGGER sandboxes_stamp_stopped BEFORE UPDATE OF state ON sandboxes
    FOR EACH ROW EXECUTE FUNCTION sandboxes_stamp_stopped();

-- Computers that are down now: the last write is the best known end of their last run (later than
-- the truth, which only gives people more time).
UPDATE sandboxes SET home_stopped_at = updated_at
 WHERE state IN ('stopped', 'stopping', 'failed') AND last_active_at IS NOT NULL;
