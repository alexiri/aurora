-- P6-XORG-1 (D-543, D-549, C-1248..C-1251, SEC-190): agent links across organizations.
--
-- The switch itself is `organizations.settings.agent_links_cross_org` (JSON settings, validated
-- by the API; no column). Two derived values are kept beside it so the task paths, which hold a
-- connection and no application state, can decide without the instance governance:
--
-- * `organizations.llm_reach`: the organization's effective LLM governance reduced to what the
--   governance gate compares: `{ "<endpoint id>": ["organization", "workspace"] }` for every
--   endpoint the organization permits, with its effective key scopes. Written by the `08 §11.2`
--   re-evaluation (governance change, instance change) and when a link is created or the setting
--   changes. `NULL` = never computed: the gate then fails closed.
-- * `agent_links.paused_reason`: why a cross-organization link is paused right now (`NULL` =
--   active; a same-organization link is never paused). The task checks do not read it (they
--   decide live); it makes the pause and resume audit rows happen once per transition.

ALTER TABLE organizations ADD COLUMN llm_reach jsonb;

ALTER TABLE agent_links ADD COLUMN paused_reason text
    CHECK (paused_reason IN ('setting_off', 'not_partner', 'governance_gate'));
