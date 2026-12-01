/**
 * (P6-CHL-3) The reads the "Where agents answer" cards make, answered empty: for the tests of the pages that now hold a
 * card (Chat platforms in Administration and in an organization, the workspace's General tab, the agent's chats).
 */
import { json } from "./api";

type Handler = (req: Request) => Response;

const noRules: Handler = () => json(200, { items: [], next_cursor: null });

/** The instance setting section `channels` as the server serves it. */
export const channelsSection = (value = 100, source = "default", locked = false) => ({
  section: "channels",
  title: "Chat channels",
  description: "Where agents answer in chat.",
  editable: true,
  generation: 1,
  settings: [
    {
      key: "channels.max_members",
      value,
      default: 100,
      source,
      locked,
      helm_key: "channels.maxMembers",
      schema: { type: "integer", min: 2, max: 1000000 },
    },
  ],
  fields: [{ key: "channels.max_members", label: "Largest channel agents answer in", help: "Agents stay silent in larger channels.", kind: "int" }],
});

export const instanceRuleRoutes = (): Record<string, Handler> => ({
  "GET /v1/admin/settings/channels": () => json(200, channelsSection()),
  "GET /v1/admin/channel-space-rules": noRules,
});

export const orgRuleRoutes = (org = "o1"): Record<string, Handler> => ({
  [`GET /v1/orgs/${org}/channel-space-rules`]: noRules,
});

export const workspaceRuleRoutes = (ws = "w1"): Record<string, Handler> => ({
  [`GET /v1/workspaces/${ws}/channel-space-rules`]: noRules,
  [`GET /v1/workspaces/${ws}/channel-rule-platforms`]: () => json(200, { items: [] }),
});

export const agentRuleRoutes = (agent = "a1"): Record<string, Handler> => ({
  [`GET /v1/agents/${agent}`]: () => json(200, { id: agent, channel_max_members: null, effective_channel_max_members: { value: 100, level: "instance" } }),
  [`GET /v1/agents/${agent}/channel-space-rules`]: noRules,
});
