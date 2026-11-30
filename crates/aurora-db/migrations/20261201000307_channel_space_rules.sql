-- P6-CHL-1 (D-534, D-536, C-1223, SEC-184): where agents answer. Allow and deny entries per chat
-- space at four levels (instance, organization, workspace, agent), and the workspace's and the
-- agent's own member limits (docs/13 §5.15). The organization's limit is
-- `organizations.settings.channels.max_members`; the instance's is the instance setting
-- `channels.max_members`. Additive. The gateway database role gets nothing here.
-- The target of the agent entries' composite foreign key.
ALTER TABLE agents ADD CONSTRAINT agents_id_workspace_uq UNIQUE (id, workspace_id);

CREATE TABLE channel_space_rules (
    id             uuid PRIMARY KEY,
    level          text NOT NULL CONSTRAINT channel_space_rules_level_check
                       CHECK (level IN ('instance', 'org', 'workspace', 'agent')),
    org_id         uuid REFERENCES organizations (id) ON DELETE CASCADE,
    workspace_id   uuid,
    agent_id       uuid,
    integration_id uuid NOT NULL REFERENCES channel_integrations (id) ON DELETE CASCADE,
    space_ref      text NOT NULL CHECK (char_length(space_ref) BETWEEN 1 AND 256),
    space_label    text NOT NULL,
    -- The space's kind when the entry was made: decides who may read its label.
    space_kind     text NOT NULL CHECK (space_kind IN ('channel', 'private')),
    effect         text NOT NULL CHECK (effect IN ('allow', 'deny')),
    created_by     uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    -- A workspace or agent entry carries that workspace's own organization.
    CONSTRAINT channel_space_rules_workspace_fk FOREIGN KEY (workspace_id, org_id)
        REFERENCES workspaces (id, org_id) ON DELETE CASCADE,
    -- An agent entry carries that agent's own workspace. The scope check below sets both columns
    -- or neither, so no agent id goes unchecked.
    CONSTRAINT channel_space_rules_agent_fk FOREIGN KEY (agent_id, workspace_id)
        REFERENCES agents (id, workspace_id) ON DELETE CASCADE,
    CONSTRAINT channel_space_rules_scope_check CHECK (
        (level = 'instance' AND org_id IS NULL AND workspace_id IS NULL AND agent_id IS NULL)
        OR (level = 'org' AND org_id IS NOT NULL AND workspace_id IS NULL AND agent_id IS NULL)
        OR (level = 'workspace' AND org_id IS NOT NULL AND workspace_id IS NOT NULL
            AND agent_id IS NULL)
        OR (level = 'agent' AND org_id IS NOT NULL AND workspace_id IS NOT NULL
            AND agent_id IS NOT NULL))
);
-- One entry per (level scope, integration, space).
CREATE UNIQUE INDEX channel_space_rules_scope_space_uq ON channel_space_rules (
    level,
    coalesce(org_id, '00000000-0000-0000-0000-000000000000'::uuid),
    coalesce(workspace_id, '00000000-0000-0000-0000-000000000000'::uuid),
    coalesce(agent_id, '00000000-0000-0000-0000-000000000000'::uuid),
    integration_id,
    space_ref);
CREATE INDEX channel_space_rules_space_idx ON channel_space_rules (integration_id, space_ref);
CREATE INDEX channel_space_rules_org_idx ON channel_space_rules (org_id) WHERE org_id IS NOT NULL;
CREATE INDEX channel_space_rules_workspace_idx
    ON channel_space_rules (workspace_id) WHERE workspace_id IS NOT NULL;
CREATE INDEX channel_space_rules_agent_idx
    ON channel_space_rules (agent_id) WHERE agent_id IS NOT NULL;
CREATE INDEX channel_space_rules_created_by_idx
    ON channel_space_rules (created_by) WHERE created_by IS NOT NULL;

ALTER TABLE workspaces ADD COLUMN channel_max_members int
    CONSTRAINT workspaces_channel_max_members_check CHECK (channel_max_members >= 2);
ALTER TABLE agents ADD COLUMN channel_max_members int
    CONSTRAINT agents_channel_max_members_check CHECK (channel_max_members >= 2);
