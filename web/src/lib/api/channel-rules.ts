"use client";

import { useMutation, useQueries, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";

import { api } from "./client";
import { retryUnlessClientError } from "./errors";
import { fetchAllPages, PAGE_LIMIT } from "./paging";
import { queryKeys } from "./queries";
import type { components } from "./schema";
import { unwrap } from "./unwrap";

type S = components["schemas"];
export type ChannelSpaceRule = S["ChannelSpaceRule"];
export type RuleEffect = S["ChannelRuleEffect"];
export type RuleLevel = S["RuleLevel"];
export type EffectiveChannelRules = S["EffectiveChannelRules"];
export type PickerSpace = S["MySpace"];

/** Why a space is closed for an agent (C-1225). A bound space that isn't a public channel comes without `member_count`. */
export type Closed = S["Closed"];

/** Whose lists and limit a screen edits. Each has its own routes, for the people who may edit it (C-1224). */
export type RuleScope =
  | { level: "instance"; integrationId: string }
  | { level: "org"; orgId: string }
  | { level: "workspace"; wsId: string }
  | { level: "agent"; agentId: string };

const scopeId = (s: RuleScope): string =>
  s.level === "instance" ? s.integrationId : s.level === "org" ? s.orgId : s.level === "workspace" ? s.wsId : s.agentId;

export const ruleKeys = {
  all: ["channel-space-rules"] as const,
  list: (s: RuleScope) => ["channel-space-rules", s.level, scopeId(s)] as const,
  picker: (integration: string, query: string) => ["channel-integrations", integration, "rule-spaces", query] as const,
  workspacePlatforms: (ws: string) => ["workspaces", ws, "channel-rule-platforms"] as const,
  effective: (agent: string, integration: string) => ["agents", agent, "channel-rules", integration] as const,
  agentLimit: (agent: string) => ["agents", agent, "channel-limit"] as const,
};

/** (C-1232) The connections a workspace's lists can name (its own-right owners): the active ones serving its organization. */
export function useWorkspaceRulePlatforms(ws: string) {
  return useQuery({
    queryKey: ruleKeys.workspacePlatforms(ws),
    queryFn: () => unwrap(api.GET("/v1/workspaces/{ws}/channel-rule-platforms", { params: { path: { ws } } })),
    retry: retryUnlessClientError,
  });
}

/** The agent as its own read gives it: the list's agents carry no limit in force. */
export function useAgentChannelLimit(agent: string) {
  return useQuery({
    queryKey: ruleKeys.agentLimit(agent),
    queryFn: () => unwrap(api.GET("/v1/agents/{agent}", { params: { path: { agent } } })),
    retry: retryUnlessClientError,
  });
}

function listPage(scope: RuleScope, cursor: string | undefined) {
  const query = { limit: PAGE_LIMIT, cursor };
  switch (scope.level) {
    case "instance":
      return unwrap(api.GET("/v1/admin/channel-space-rules", { params: { query: { ...query, integration_id: scope.integrationId } } }));
    case "org":
      return unwrap(api.GET("/v1/orgs/{org}/channel-space-rules", { params: { path: { org: scope.orgId }, query } }));
    case "workspace":
      return unwrap(api.GET("/v1/workspaces/{ws}/channel-space-rules", { params: { path: { ws: scope.wsId }, query } }));
    case "agent":
      return unwrap(api.GET("/v1/agents/{agent}/channel-space-rules", { params: { path: { agent: scope.agentId }, query } }));
  }
}

/** One level's entries (for the instance: those of one platform connection). */
export function useChannelRules(scope: RuleScope) {
  return useQuery({
    queryKey: ruleKeys.list(scope),
    queryFn: () => fetchAllPages((cursor) => listPage(scope, cursor)),
    retry: retryUnlessClientError,
    // A private channel's label depends on who is a member now.
    staleTime: 0,
  });
}

/** What a changed list or limit changes elsewhere: why agents are silent, and the limits in force below. */
export function invalidateRuleReaders(qc: QueryClient) {
  return qc.invalidateQueries({
    predicate: (q) => q.queryKey[0] === "agents" && (q.queryKey[2] === "space-bindings" || q.queryKey[2] === "channel-rules"),
  });
}

export function useCreateChannelRule(scope: RuleScope) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: S["CreateChannelSpaceRuleRequest"]) => {
      switch (scope.level) {
        case "instance":
          return unwrap(api.POST("/v1/admin/channel-space-rules", { body }));
        case "org":
          return unwrap(api.POST("/v1/orgs/{org}/channel-space-rules", { params: { path: { org: scope.orgId } }, body }));
        case "workspace":
          return unwrap(api.POST("/v1/workspaces/{ws}/channel-space-rules", { params: { path: { ws: scope.wsId } }, body }));
        case "agent":
          return unwrap(api.POST("/v1/agents/{agent}/channel-space-rules", { params: { path: { agent: scope.agentId } }, body }));
      }
    },
    onSuccess: () => Promise.all([qc.invalidateQueries({ queryKey: ruleKeys.list(scope) }), invalidateRuleReaders(qc)]),
  });
}

export function useDeleteChannelRule(scope: RuleScope) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => {
      switch (scope.level) {
        case "instance":
          return unwrap(api.DELETE("/v1/admin/channel-space-rules/{id}", { params: { path: { id } } }));
        case "org":
          return unwrap(api.DELETE("/v1/orgs/{org}/channel-space-rules/{id}", { params: { path: { org: scope.orgId, id } } }));
        case "workspace":
          return unwrap(api.DELETE("/v1/workspaces/{ws}/channel-space-rules/{id}", { params: { path: { ws: scope.wsId, id } } }));
        case "agent":
          return unwrap(api.DELETE("/v1/agents/{agent}/channel-space-rules/{id}", { params: { path: { agent: scope.agentId, id } } }));
      }
    },
    onSettled: () => Promise.all([qc.invalidateQueries({ queryKey: ruleKeys.list(scope) }), invalidateRuleReaders(qc)]),
  });
}

/** The channels the caller may put on a list (C-1225): the server decides which private ones they see. */
export function useRuleSpaces(integration: string, query: string) {
  return useQuery({
    queryKey: ruleKeys.picker(integration, query),
    queryFn: () =>
      unwrap(
        api.GET("/v1/integrations/{id}/spaces", {
          params: { path: { id: integration }, query: { for: "rules", limit: 50, ...(query ? { query } : {}) } },
        }),
      ),
    retry: retryUnlessClientError,
    staleTime: 0,
    gcTime: 0,
  });
}

/** The effective rule of an agent on each of these platforms (own-right owners). Read only when asked for. */
export function useEffectiveChannelRules(agent: string, integrations: string[], enabled: boolean) {
  return useQueries({
    queries: integrations.map((integration) => ({
      queryKey: ruleKeys.effective(agent, integration),
      queryFn: () =>
        unwrap(api.GET("/v1/agents/{agent}/channel-rules", { params: { path: { agent }, query: { integration_id: integration } } })),
      enabled,
      retry: retryUnlessClientError,
      staleTime: 0,
    })),
  });
}

/** A level's member limit (`null` = inherit), written through that level's own `PATCH`. */
export function useSaveChannelLimit(scope: Exclude<RuleScope, { level: "instance" }>) {
  const qc = useQueryClient();
  return useMutation<unknown, unknown, number | null>({
    mutationFn: (value: number | null) => {
      switch (scope.level) {
        case "org":
          return unwrap(api.PATCH("/v1/orgs/{org}", { params: { path: { org: scope.orgId } }, body: { settings: { channel_max_members: value } } }));
        case "workspace":
          return unwrap(api.PATCH("/v1/workspaces/{ws}", { params: { path: { ws: scope.wsId } }, body: { channel_max_members: value } }));
        case "agent":
          return unwrap(api.PATCH("/v1/agents/{agent}", { params: { path: { agent: scope.agentId } }, body: { channel_max_members: value } }));
      }
    },
    onSuccess: () => {
      const own =
        scope.level === "org" ? queryKeys.org(scope.orgId) : scope.level === "workspace" ? queryKeys.workspace(scope.wsId) : ruleKeys.agentLimit(scope.agentId);
      return Promise.all([qc.invalidateQueries({ queryKey: own }), invalidateRuleReaders(qc)]);
    },
  });
}
