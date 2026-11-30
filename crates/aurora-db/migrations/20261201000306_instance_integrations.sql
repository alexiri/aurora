-- P6-ICH-1 (D-532, D-533, C-1215, SEC-183): chat platforms and issue trackers connected once by an
-- instance admin, for every organization or selected ones (docs/13 §5.14).
-- `channel_integrations.org_id` null is an instance integration, as `app_instances.org_id` null is
-- instance-wide; `UNIQUE (connector_id, tenant_ref)` is unchanged, so a tenant is bound once.
-- Additive: every existing row keeps its organization and gets `serves = 'all'`.
ALTER TABLE channel_integrations ALTER COLUMN org_id DROP NOT NULL;
ALTER TABLE channel_integrations ADD COLUMN serves text NOT NULL DEFAULT 'all'
    CONSTRAINT channel_integrations_serves_values_check CHECK (serves IN ('all', 'selected'));
ALTER TABLE channel_integrations ADD CONSTRAINT channel_integrations_serves_check
    CHECK (org_id IS NULL OR serves = 'all');

-- Per organization on an instance integration: the instance admin's selection (`serves =
-- 'selected'`) and the organization's own switch (tighten-only). A row with both flags false is
-- deleted by the service. The gateway database role gets nothing here.
CREATE TABLE channel_integration_orgs (
    integration_id  uuid NOT NULL REFERENCES channel_integrations (id) ON DELETE CASCADE,
    org_id          uuid NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    selected        boolean NOT NULL DEFAULT false,
    switched_off    boolean NOT NULL DEFAULT false,
    switched_off_by uuid REFERENCES users (id) ON DELETE SET NULL,
    switched_off_at timestamptz,
    PRIMARY KEY (integration_id, org_id)
);
CREATE INDEX channel_integration_orgs_org_idx ON channel_integration_orgs (org_id);
CREATE INDEX channel_integration_orgs_switched_off_by_idx
    ON channel_integration_orgs (switched_off_by) WHERE switched_off_by IS NOT NULL;
