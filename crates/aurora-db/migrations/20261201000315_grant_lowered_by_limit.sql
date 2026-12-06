-- P6-GL2-4C (phase 6 roles, C-1261): who lowered a grant, and when.
--
-- An organization's limit that lowers an agent's grant (the limit of an organization's account, a
-- role or a level, `via: "limit"`) leaves the grant with the organization and the time, so the
-- agent's Access tab can say "Lowered by <org>'s limit". A person saving the grant again clears
-- both. If the organization is deleted the organization half goes with it and the API shows no marker.
ALTER TABLE grants
    ADD COLUMN lowered_by_org_id uuid NULL REFERENCES organizations (id) ON DELETE SET NULL,
    ADD COLUMN lowered_at timestamptz NULL;
