-- (FIX-363, D-584, C-1274) Only the instance triages tool problems: an issue has one state and one
-- history, the instance's (`org_id` null). The organizations' own triage state, history and Undo
-- records are deleted, and the constraints keep any code path from writing one again. The columns
-- stay; dropping them is a later cleanup.
DELETE FROM friction_issue_states WHERE org_id IS NOT NULL;
DELETE FROM friction_issue_events WHERE org_id IS NOT NULL;

-- No row has an organization any more, so the partial index over them holds nothing.
DROP INDEX friction_issue_states_org_idx;

ALTER TABLE friction_issue_states
    ADD CONSTRAINT friction_issue_states_instance_only CHECK (org_id IS NULL);
ALTER TABLE friction_issue_events
    ADD CONSTRAINT friction_issue_events_instance_only CHECK (org_id IS NULL);
