"use client";

import { useMutation, useQuery, useQueryClient, type MutationKey, type QueryClient } from "@tanstack/react-query";

import { answerReadinessKey } from "./answer-readiness";
import { agentAiKeysKey } from "./agent-ai-keys";
import { api, ApiError } from "./client";
import { policyKeys } from "./policy";
import type { components } from "./schema";
import { unwrap } from "./unwrap";

type S = components["schemas"];
export type ModelReadiness = S["ModelReadiness"];
export type KeyReadiness = S["KeyReadiness"];

/** What a credential-side grant is about. */
export type GrantTarget = { kind: "secret" | "connection"; id: string };

export const grantKeys = {
  secret: (id: string) => ["credential-grants", "secret", id] as const,
  connection: (id: string) => ["credential-grants", "connection", id] as const,
  readiness: (agentId: string) => ["model-readiness", agentId] as const,
};

const listKey = (t: GrantTarget) => (t.kind === "secret" ? grantKeys.secret(t.id) : grantKeys.connection(t.id));

/** Grants changed: the credential's own list, every touched agent's grants/effective view and the model readiness. */
function invalidateGrants(qc: QueryClient, target: GrantTarget, agentIds: string[]) {
  void qc.invalidateQueries({ queryKey: listKey(target) });
  // (C-917) Every grant write changes who can use an account and at which level.
  void qc.invalidateQueries({ queryKey: ["accounts"] });
  for (const a of agentIds) {
    void qc.invalidateQueries({ queryKey: policyKeys.grants(a) });
    void qc.invalidateQueries({ queryKey: policyKeys.effective(a) });
    void qc.invalidateQueries({ queryKey: grantKeys.readiness(a) });
    // The agent's model lists (the default model's and, per key, the sizes').
    void qc.invalidateQueries({ queryKey: ["agents", a, "models"] });
    // (C-1062) Whether the agent can answer: the header and the empty chat follow a grant at once.
    void qc.invalidateQueries({ queryKey: answerReadinessKey(a) });
    // (C-1168) The keys the agent could still be given: the granted one leaves the list.
    void qc.invalidateQueries({ queryKey: agentAiKeysKey(a) });
  }
}

/** Per-key readiness and the default model of a hosted agent (C-500; owners only). */
export function useModelReadiness(agentId: string, enabled = true) {
  return useQuery({
    queryKey: grantKeys.readiness(agentId),
    enabled,
    queryFn: () => unwrap(api.GET("/v1/agents/{agent}/model-readiness", { params: { path: { agent: agentId } } })),
    retry: false,
  });
}

/** An agent that holds a secret or a connection (`GET …/grants`, C-503/C-504), one row shape for both. */
export interface GrantedAgent {
  agent_id: string;
  agent_name: string;
  workspace_id: string;
  workspace_name: string;
}

export function useCredentialGrants(target: GrantTarget, enabled = true) {
  return useQuery({
    queryKey: listKey(target),
    enabled,
    retry: false,
    queryFn: async (): Promise<GrantedAgent[]> => {
      const items =
        target.kind === "secret"
          ? (await unwrap(api.GET("/v1/secrets/{id}/grants", { params: { path: { id: target.id } } }))).items
          : (await unwrap(api.GET("/v1/connections/{id}/grants", { params: { path: { id: target.id } } }))).items;
      return items.map((g) => ({
        agent_id: g.agent_id,
        agent_name: g.agent_name,
        workspace_id: g.workspace_id,
        workspace_name: g.workspace_name,
      }));
    },
  });
}

export interface AddGrantsInput {
  agentIds: string[];
  /** Connections only: the grant to give (`mode`, `allow_tools`, `ask_tools`, `ask_timeout_secs`, C-504). Absent = `full`. */
  grant?: PutConnectionGrant;
}

export interface AddGrantsResult {
  created: string[];
  existing: string[];
}

/** Bulk add (C-503, C-504). All-or-nothing: a failure carries `details.agent_id`. */
export function useAddCredentialGrants(target: GrantTarget, mutationKey?: MutationKey) {
  const qc = useQueryClient();
  return useMutation({
    mutationKey,
    mutationFn: async ({ agentIds, grant }: AddGrantsInput): Promise<AddGrantsResult> => {
      const items =
        target.kind === "secret"
          ? (
              await unwrap(
                api.POST("/v1/secrets/{id}/grants", { params: { path: { id: target.id } }, body: { agent_ids: agentIds } }),
              )
            ).items
          : (
              await unwrap(
                api.POST("/v1/connections/{id}/grants", {
                  params: { path: { id: target.id } },
                  body: { agent_ids: agentIds, ...(grant ?? { mode: "full" as const }) },
                }),
              )
            ).items;
      return {
        created: items.filter((i) => i.status === "created").map((i) => i.agent_id),
        existing: items.filter((i) => i.status === "existing").map((i) => i.agent_id),
      };
    },
    onSuccess: (_r, v) => invalidateGrants(qc, target, v.agentIds),
  });
}

/**
 * (FIX-249, C-1168) One grant from the "Use another key" pickers: grants one secret to one agent
 * and refreshes every view that follows a grant (the answer check, the key lists, the accounts).
 */
export function useGrantSecretToAgent(mutationKey?: MutationKey) {
  const qc = useQueryClient();
  return useMutation({
    mutationKey,
    mutationFn: ({ secretId, agentId }: { secretId: string; agentId: string }) =>
      unwrap(api.POST("/v1/secrets/{id}/grants", { params: { path: { id: secretId } }, body: { agent_ids: [agentId] } })),
    onSuccess: (_r, v) => invalidateGrants(qc, { kind: "secret", id: v.secretId }, [v.agentId]),
  });
}

/** Removal stays the agent-side `DELETE` (D-137). */
export function useRemoveCredentialGrant(target: GrantTarget) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: async (agentId: string) => {
      const { error, response } =
        target.kind === "secret"
          ? await api.DELETE("/v1/agents/{agent}/grants/secrets/{secret}", { params: { path: { agent: agentId, secret: target.id } } })
          : await api.DELETE("/v1/agents/{agent}/grants/connections/{conn}", { params: { path: { agent: agentId, conn: target.id } } });
      if (error !== undefined || !response.ok) throw ApiError.fromBody(error, response.status);
    },
    onSuccess: (_r, agentId) => invalidateGrants(qc, target, [agentId]),
  });
}

export type ConnectionGrant = S["ConnectionGrant"];
export type PutConnectionGrant = S["PutConnectionGrant"];

/** The agent-side per-connection editor: one agent's grant changed, so its views and the connection's list refresh. */
function invalidateAgentGrant(qc: QueryClient, agentId: string, connectionId: string) {
  invalidateGrants(qc, { kind: "connection", id: connectionId }, [agentId]);
}

/** `PUT /v1/agents/{agent}/grants/connections/{conn}` (create or replace). */
export function usePutAgentConnectionGrant(agentId: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ connectionId, body }: { connectionId: string; body: PutConnectionGrant }) =>
      unwrap(api.PUT("/v1/agents/{agent}/grants/connections/{conn}", { params: { path: { agent: agentId, conn: connectionId } }, body })),
    onSuccess: (_r, v) => invalidateAgentGrant(qc, agentId, v.connectionId),
  });
}

/**
 * `PUT /v1/agents/{agent}/grants/apps/{app}` (FIX-154, C-896): give an agent a credential-free app in one step — the
 * API reuses the workspace's connection of the app or creates it. Refreshes the grants, connections and apps lists.
 */
export function grantApp(agentId: string, appId: string, body: PutConnectionGrant) {
  return unwrap(api.PUT("/v1/agents/{agent}/grants/apps/{app}", { params: { path: { agent: agentId, app: appId } }, body }));
}

export function useGrantApp(agentId: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ appId, body }: { appId: string; body: PutConnectionGrant }) => grantApp(agentId, appId, body),
    onSuccess: (r) => {
      invalidateAgentGrant(qc, agentId, r.connection.id);
      void qc.invalidateQueries({ queryKey: ["connections"] });
      void qc.invalidateQueries({ queryKey: ["apps"] });
    },
  });
}

/** The agent id a failed bulk grant names in `details.agent_id`, if any. */
export function failingAgentId(err: unknown): string | null {
  if (!(err instanceof ApiError)) return null;
  const d = err.details as { agent_id?: unknown } | null;
  return typeof d?.agent_id === "string" ? d.agent_id : null;
}
