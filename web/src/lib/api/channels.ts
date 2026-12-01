"use client";

import { useMutation, useQuery, useQueryClient, type QueryClient, type QueryKey } from "@tanstack/react-query";

import { api } from "./client";
import { retryUnlessClientError } from "./errors";
import { useInvalidatingMutation } from "./mutations";
import { fetchAllPages, PAGE_LIMIT } from "./paging";
import type { components } from "./schema";
import { unwrap } from "./unwrap";

type S = components["schemas"];
export type ChannelIntegration = S["ChannelIntegration"];
/** (C-1216) An integration as an instance admin lists it: with its organization and what each organization has on it. */
export type AdminChannelIntegration = S["AdminChannelIntegration"];
export type ServesMode = S["ServesMode"];
/** `served` is false while the agent's organization doesn't use the integration (`13 §5.14`). */
export type Presence = S["Presence"];
export type DmDefaultOption = S["DmDefaultOption"];
/** The admin 409 `tenant_already_bound`, and the organization's own (C-1216). */
export interface AlreadyBound {
  bound_scope?: S["ChannelScope"];
  offered?: boolean;
  org?: { id: string; name: string } | null;
  promotable?: boolean;
  integration_id?: string;
  tenant_label?: string;
}

/**
 * Whose integration a screen is making or changing: an organization's, or (by an instance admin) one connected for every
 * organization or selected ones. The routes to create and probe differ; the routes by id are the same (C-1218).
 */
export type IntegrationOwner = { kind: "org"; orgId: string } | { kind: "instance" };
export type NewIntegration = S["CreateIntegrationRequest"] & { serves?: ServesMode; org_ids?: string[] };
export type PresenceOption = S["PresenceOption"];
/** (C-1230) One chat of an agent as the workspace's list gives it, and (C-1231) one of an organization's agents on a connection. */
export type PresenceSummary = S["PresenceSummary"];
export type IntegrationAgent = S["IntegrationAgent"];
export type PresenceMode = S["PresenceMode"];
export type SpaceBinding = S["SpaceBinding"];
export type UserLink = S["UserLink"];
export type DmDefault = S["DmDefault"];
export type ReachGrant = S["ReachGrant"];
export type Listen = S["Listen"];
export type MySpace = S["MySpace"];

export const channelKeys = {
  integrations: (org: string) => ["orgs", org, "channel-integrations"] as const,
  adminIntegrations: ["admin", "channel-integrations"] as const,
  userLinks: (integration: string) => ["channel-integrations", integration, "user-links"] as const,
  presences: (agent: string) => ["agents", agent, "presences"] as const,
  presenceOptions: (agent: string) => ["agents", agent, "presence-options"] as const,
  bindings: (agent: string) => ["agents", agent, "space-bindings"] as const,
  mySpaces: (integration: string, agent: string) => ["channel-integrations", integration, "my-spaces", agent] as const,
  reach: (agent: string) => ["agents", agent, "reach"] as const,
  workspaceChats: (ws: string) => ["workspaces", ws, "agent-chats"] as const,
  /** Under the organization's integrations, so whatever changes those reads this again. */
  integrationAgents: (org: string, integration: string) => ["orgs", org, "channel-integrations", integration, "agents"] as const,
  myLinks: ["me", "channel-links"] as const,
  myPlatforms: ["me", "chat-platforms"] as const,
  dmDefaults: ["me", "dm-defaults"] as const,
  dmDefaultOptions: (integration: string) => ["me", "dm-default-options", integration] as const,
};

/** The lists that summarise many agents' chats: a workspace's (C-1230) and a connection's (C-1231). */
const isChatSummary = (k: QueryKey): boolean =>
  (k[0] === "workspaces" && k[2] === "agent-chats") || (k[0] === "orgs" && k[2] === "channel-integrations" && k[4] === "agents");

/** A change to one agent's chats doesn't know which of those lists hold the agent, so every cached one is read again. */
export const invalidateChatSummaries =(qc: QueryClient) => qc.invalidateQueries({ predicate: (q) => isChatSummary(q.queryKey) });

/** `useInvalidatingMutation` for a change to where an agent is in chat: its own `keys` and the summaries. */
function useChatMutation<V, R>(mutationFn: (vars: V) => Promise<R>, ...keys: QueryKey[]) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn,
    onSuccess: () => Promise.all([...keys.map((queryKey) => qc.invalidateQueries({ queryKey })), invalidateChatSummaries(qc)]),
  });
}

export function useIntegrations(orgId: string | undefined) {
  return useQuery({
    queryKey: channelKeys.integrations(orgId ?? ""),
    queryFn: () =>
      unwrap(
        api.GET("/v1/orgs/{org}/channel-integrations", {
          params: { path: { org: orgId! }, query: { limit: 200 } },
        }),
      ),
    enabled: !!orgId,
    retry: retryUnlessClientError,
  });
}

/** The create response also carries the server's webhook, once (C-1190); `null` when the platform has none. */
export type CreatedIntegration = S["CreatedChannelIntegration"];

/** The list an owner's changes show up in. */
const listKey = (owner: IntegrationOwner) =>
  owner.kind === "org" ? channelKeys.integrations(owner.orgId) : channelKeys.adminIntegrations;

export function useCreateIntegration(owner: IntegrationOwner) {
  const qc = useQueryClient();
  return useMutation({
    // The response holds a one-time webhook secret: it must not stay in the mutation cache.
    gcTime: 0,
    mutationFn: (body: NewIntegration): Promise<CreatedIntegration> =>
      owner.kind === "org"
        ? unwrap(api.POST("/v1/orgs/{org}/channel-integrations", { params: { path: { org: owner.orgId } }, body }))
        : unwrap(api.POST("/v1/admin/channel-integrations", { body })),
    onSuccess: () => qc.invalidateQueries({ queryKey: listKey(owner) }),
  });
}

/** (C-1190) A new webhook secret; the old one stops working. The answer is the only read of the new one. */
export function useRegenerateDoorbell() {
  return useMutation({
    gcTime: 0,
    mutationFn: (id: string) =>
      unwrap(api.POST("/v1/channel-integrations/{id}/doorbell-secret", { params: { path: { id } } })),
  });
}

/** Check credentials and list the choices a field takes from the platform (C-711); stores nothing. */
export function useProbeIntegration(owner: IntegrationOwner) {
  return useMutation({
    gcTime: 0,
    mutationFn: (body: S["ProbeIntegrationRequest"]) =>
      owner.kind === "org"
        ? unwrap(api.POST("/v1/orgs/{org}/channel-integrations:probe", { params: { path: { org: owner.orgId } }, body }))
        : unwrap(api.POST("/v1/admin/channel-integrations:probe", { body })),
  });
}

export function usePatchIntegration(owner: IntegrationOwner) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: S["PatchIntegrationRequest"] }) =>
      unwrap(api.PATCH("/v1/channel-integrations/{id}", { params: { path: { id } }, body })),
    onSettled: () => qc.invalidateQueries({ queryKey: listKey(owner) }),
  });
}

export function useDeleteIntegration(owner: IntegrationOwner) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) =>
      unwrap(api.DELETE("/v1/channel-integrations/{id}", { params: { path: { id } } })),
    onSuccess: () => qc.invalidateQueries({ queryKey: listKey(owner) }),
  });
}

/** (C-1216) Every connection of one platform: the instance's own (`instance`) or the organizations' (`org`). */
export function useAdminIntegrations(connectorId: string, scope: "instance" | "org", enabled = true) {
  return useQuery({
    queryKey: [...channelKeys.adminIntegrations, connectorId, scope] as const,
    queryFn: () =>
      fetchAllPages((cursor) =>
        unwrap(api.GET("/v1/admin/channel-integrations", { params: { query: { connector_id: connectorId, scope, limit: PAGE_LIMIT, cursor } } })),
      ),
    enabled,
    retry: retryUnlessClientError,
  });
}

/** (C-1217) Who uses an instance integration. Deletes nothing. */
export function useSetServedOrgs() {
  return useInvalidatingMutation(
    ({ id, body }: { id: string; body: S["ServedOrgsRequest"] }) =>
      unwrap(api.PUT("/v1/admin/channel-integrations/{id}/served-orgs", { params: { path: { id } }, body })),
    channelKeys.adminIntegrations,
  );
}

/** (C-1219) Turn an organization's integration into one for every organization or selected ones. */
export function usePromoteIntegration() {
  return useInvalidatingMutation(
    ({ id, body }: { id: string; body: S["ServedOrgsRequest"] }) =>
      unwrap(api.POST("/v1/admin/channel-integrations/{id}/promote", { params: { path: { id } }, body })),
    channelKeys.adminIntegrations,
  );
}

/** (C-1217) The organization's own switch, "Use in <Org>". */
export function useSetOrgUse(orgId: string) {
  return useInvalidatingMutation(
    ({ id, in_use }: { id: string; in_use: boolean }) =>
      unwrap(api.PUT("/v1/orgs/{org}/channel-integrations/{id}/use", { params: { path: { org: orgId, id } }, body: { in_use } })),
    channelKeys.integrations(orgId),
    ["connector-availability"],
  );
}

export function useIntegrationUserLinks(integration: string, enabled: boolean) {
  return useQuery({
    queryKey: channelKeys.userLinks(integration),
    queryFn: () =>
      fetchAllPages<{ items: UserLink[]; next_cursor?: string | null }>((cursor) =>
        unwrap(api.GET("/v1/channel-integrations/{id}/user-links", { params: { path: { id: integration }, query: { limit: PAGE_LIMIT, cursor } } })),
      ),
    enabled,
    retry: retryUnlessClientError,
  });
}

export function useDeleteUserLink(integration: string) {
  return useInvalidatingMutation((id: string) => unwrap(api.DELETE("/v1/user-links/{id}", { params: { path: { id } } })), channelKeys.userLinks(integration));
}

export function usePresences(agent: string, enabled = true) {
  return useQuery({
    queryKey: channelKeys.presences(agent),
    enabled,
    queryFn: () => unwrap(api.GET("/v1/agents/{agent}/presences", { params: { path: { agent } } })),
    retry: retryUnlessClientError,
  });
}

/** (C-1230) Where the workspace's agents are in chat, in one read. Disabled without a workspace id. */
export function useWorkspaceAgentChats(wsId: string | undefined) {
  return useQuery({
    queryKey: channelKeys.workspaceChats(wsId ?? ""),
    enabled: !!wsId,
    queryFn: () => unwrap(api.GET("/v1/workspaces/{ws}/agent-chats", { params: { path: { ws: wsId! } } })),
    retry: retryUnlessClientError,
  });
}

/** (C-1231) The organization's agents on one connection (organization owners and admins). */
export function useIntegrationAgents(orgId: string, integration: string) {
  return useQuery({
    queryKey: channelKeys.integrationAgents(orgId, integration),
    queryFn: () => unwrap(api.GET("/v1/orgs/{org}/channel-integrations/{id}/agents", { params: { path: { org: orgId, id: integration } } })),
    retry: retryUnlessClientError,
  });
}

export function usePresenceOptions(agent: string, enabled = true) {
  return useQuery({
    queryKey: channelKeys.presenceOptions(agent),
    enabled,
    queryFn: () => unwrap(api.GET("/v1/agents/{agent}/presence-options", { params: { path: { agent } } })),
    retry: retryUnlessClientError,
  });
}

/** The chat attach. A dedicated bot's form sends its credentials in `fields`, so nothing is kept in the cache. */
export function useAttachPresence(agent: string) {
  const qc = useQueryClient();
  return useMutation({
    // With the caller's `reset()` after success, the request (and its credentials) leaves the mutation cache at once.
    gcTime: 0,
    mutationFn: (body: S["AttachPresenceRequest"]) =>
      unwrap(api.POST("/v1/agents/{agent}/presences", { params: { path: { agent } }, body })),
    onSuccess: () =>
      Promise.all([
        qc.invalidateQueries({ queryKey: channelKeys.presences(agent) }),
        qc.invalidateQueries({ queryKey: channelKeys.presenceOptions(agent) }),
        invalidateChatSummaries(qc),
      ]),
  });
}

export function useReattachPresence(agent: string) {
  const qc = useQueryClient();
  return useMutation({
    // The request can hold a pasted token (C-1233).
    gcTime: 0,
    mutationFn: ({ id, fields, service_account }: { id: string; fields?: Record<string, string>; service_account?: boolean }) =>
      unwrap(
        api.POST("/v1/presences/{id}/reattach", {
          params: { path: { id } },
          body: { ...(fields ? { fields } : {}), ...(service_account ? { service_account } : {}) },
        }),
      ),
    onSettled: () =>
      Promise.all([
        qc.invalidateQueries({ queryKey: channelKeys.presences(agent) }),
        qc.invalidateQueries({ queryKey: channelKeys.presenceOptions(agent) }),
        invalidateChatSummaries(qc),
      ]),
  });
}

/** (C-1233) A new token of the account a pasted presence already uses. */
export function useReplacePresenceToken(agent: string) {
  const qc = useQueryClient();
  return useMutation({
    // With the caller's `reset()` after success, the token leaves the mutation cache at once.
    gcTime: 0,
    mutationFn: ({ id, fields, service_account }: { id: string; fields: Record<string, string>; service_account?: boolean }) =>
      unwrap(
        api.PUT("/v1/presences/{id}/credentials", {
          params: { path: { id } },
          body: { fields, ...(service_account ? { service_account } : {}) },
        }),
      ),
    onSettled: () =>
      Promise.all([qc.invalidateQueries({ queryKey: channelKeys.presences(agent) }), invalidateChatSummaries(qc)]),
  });
}

/**
 * The two calls that carry a pasted token (C-1185). They are plain requests, not mutations, so the token is never held
 * in the query client's mutation cache; the caller keeps it in its own state only.
 */
export const probePresence = (agent: string, body: S["ProbePresenceRequest"]) =>
  unwrap(api.POST("/v1/agents/{agent}/presences:probe", { params: { path: { agent } }, body }));

export const attachTrackerPresence = (agent: string, body: S["AttachPresenceRequest"]) =>
  unwrap(api.POST("/v1/agents/{agent}/presences", { params: { path: { agent } }, body }));

/** (C-1185) Change a presence's non-secret settings (a Jira agent's projects). */
export function usePatchPresence(agent: string) {
  return useChatMutation(
    ({ id, setup }: { id: string; setup: Record<string, unknown> }) =>
      unwrap(api.PATCH("/v1/presences/{id}", { params: { path: { id } }, body: { setup: setup as never } })),
    channelKeys.presences(agent),
  );
}

/** One app connection, for an agent's tracker row (its app and the state of its token). */
export function useConnection(id: string | undefined) {
  return useQuery({
    queryKey: ["connections", "one", id ?? ""] as const,
    queryFn: () => unwrap(api.GET("/v1/connections/{id}", { params: { path: { id: id! } } })),
    enabled: !!id,
    retry: false,
  });
}

export function useDetachPresence(agent: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => unwrap(api.DELETE("/v1/presences/{id}", { params: { path: { id } } })),
    onSuccess: () =>
      Promise.all([
        qc.invalidateQueries({ queryKey: channelKeys.presences(agent) }),
        qc.invalidateQueries({ queryKey: channelKeys.presenceOptions(agent) }),
        invalidateChatSummaries(qc),
      ]),
  });
}

export function useSpaceBindings(agent: string, enabled = true) {
  return useQuery({
    queryKey: channelKeys.bindings(agent),
    queryFn: () => unwrap(api.GET("/v1/agents/{agent}/space-bindings", { params: { path: { agent } } })),
    enabled,
    retry: retryUnlessClientError,
  });
}

/** The spaces the caller is in where the integration's shared bot is present (C-714), each with whether it is closed for the agent (C-1225). */
export function useMySpaces(integration: string, agent: string, enabled: boolean) {
  return useQuery({
    queryKey: channelKeys.mySpaces(integration, agent),
    queryFn: () =>
      unwrap(
        api.GET("/v1/integrations/{id}/spaces", {
          params: { path: { id: integration }, query: { mine: true, agent_id: agent } },
        }),
      ),
    enabled,
    retry: retryUnlessClientError,
    // A person invites the bot in Mattermost and comes back: always ask the platform again.
    staleTime: 0,
    gcTime: 0,
  });
}

/** Bind the agent to a space from the dashboard (C-713). */
export function useCreateSpaceBinding(agent: string) {
  return useChatMutation((body: S["CreateBindingRequest"]) =>
    unwrap(api.POST("/v1/agents/{agent}/space-bindings", { params: { path: { agent } }, body })), channelKeys.bindings(agent), channelKeys.presences(agent));
}

export function usePatchSpaceBinding(agent: string) {
  return useInvalidatingMutation(({ id, body }: { id: string; body: S["PatchBindingRequest"] }) =>
    unwrap(api.PATCH("/v1/space-bindings/{id}", { params: { path: { id } }, body })), channelKeys.bindings(agent));
}

export function useDeleteSpaceBinding(agent: string) {
  return useChatMutation((id: string) => unwrap(api.DELETE("/v1/space-bindings/{id}", { params: { path: { id } } })), channelKeys.bindings(agent), channelKeys.presences(agent));
}

export function useReach(agent: string) {
  return useQuery({
    queryKey: channelKeys.reach(agent),
    queryFn: () =>
      unwrap(api.GET("/v1/agents/{agent}/reach", { params: { path: { agent }, query: { limit: 100 } } })),
    retry: retryUnlessClientError,
  });
}

export function useDecideReach(agent: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: S["ReachDecisionRequest"] }) =>
      unwrap(api.POST("/v1/reach-grants/{id}/decision", { params: { path: { id } }, body })),
    // A 409 stale_revision needs the fresh row, so refetch whatever the outcome.
    onSettled: () => qc.invalidateQueries({ queryKey: channelKeys.reach(agent) }),
  });
}

/** (C-1089) The chat platforms the person can link, with the bot to message: any signed-in person may read it. */
export function useMyChatPlatforms() {
  return useQuery({
    queryKey: channelKeys.myPlatforms,
    queryFn: () => unwrap(api.GET("/v1/me/chat-platforms")),
    retry: retryUnlessClientError,
  });
}

export function useMyChannelLinks() {
  return useQuery({
    queryKey: channelKeys.myLinks,
    queryFn: () => unwrap(api.GET("/v1/me/channel-links")),
    retry: retryUnlessClientError,
  });
}

export function useUnlinkMine() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) =>
      unwrap(api.DELETE("/v1/me/channel-links/{id}", { params: { path: { id } } })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: channelKeys.myLinks });
      void qc.invalidateQueries({ queryKey: channelKeys.myPlatforms });
      void qc.invalidateQueries({ queryKey: channelKeys.dmDefaults });
    },
  });
}

/** The chat account a sign-in link token would bind (shown before the person confirms). */
export function useChannelLinkPreview(token: string | null, enabled: boolean) {
  return useQuery({
    queryKey: ["channel-link-preview", token] as const,
    queryFn: () => unwrap(api.GET("/v1/channel-links/preview", { params: { query: { token: token! } } })),
    enabled: enabled && !!token,
    retry: false,
    staleTime: Infinity,
  });
}

export function useConfirmChannelLink() {
  const qc = useQueryClient();
  return useMutation({
    // The request repeats the platform user the page showed; the server refuses a mismatch. `agent_id` (FIX-220,
    // C-1147) is the agent that answers the person's direct messages; the server checks it and attaches it.
    mutationFn: (v: { token: string; platform_user_ref: string; agent_id?: string }) =>
      unwrap(api.POST("/v1/channel-links/confirm", { body: v })),
    onSuccess: () => Promise.all([
      qc.invalidateQueries({ queryKey: channelKeys.myLinks }),
      qc.invalidateQueries({ queryKey: channelKeys.dmDefaults }),
      qc.invalidateQueries({ queryKey: ["me", "dm-default-options"] }),
      // With `agent_id` the confirm may attach that agent to the shared bot.
      invalidateChatSummaries(qc),
    ]),
  });
}

/**
 * (FIX-220, C-1147) The agents of an integration's organization the person can use, and the shared bot; `shared_bot`
 * is `null` when the integration offers no shared mode.
 */
export function useDmDefaultOptions(integrationId: string | undefined, enabled = true) {
  return useQuery({
    queryKey: channelKeys.dmDefaultOptions(integrationId ?? ""),
    queryFn: () =>
      unwrap(api.GET("/v1/me/dm-default-options", { params: { query: { integration_id: integrationId! } } })),
    enabled: enabled && !!integrationId,
    retry: false,
  });
}

export function useDmDefaults() {
  return useQuery({
    queryKey: channelKeys.dmDefaults,
    queryFn: () => unwrap(api.GET("/v1/me/dm-defaults")),
    retry: retryUnlessClientError,
  });
}

export function useSetDmDefault() {
  // The PUT may attach the agent to the shared bot (C-1147), so the options' `attached` flags change too.
  return useChatMutation(
    (body: S["SetDmDefaultRequest"]) => unwrap(api.PUT("/v1/me/dm-defaults", { body })),
    channelKeys.dmDefaults,
    ["me", "dm-default-options"],
  );
}
