"use client";

import { keepPreviousData, useInfiniteQuery, useQuery } from "@tanstack/react-query";

import { api } from "./client";
import { retryUnlessClientError } from "./errors";
import type { Org } from "./queries";
import type { components } from "./schema";
import { unwrap } from "./unwrap";

type S = components["schemas"];
export type CrossOrgSettings = S["CrossOrgSettings"];
export type CrossOrgPatch = S["CrossOrgPatch"];
export type CrossOrgLink = S["CrossOrgLink"];

/** Most links `GET /v1/orgs/{org}/agent-links` returns (C-1251). */
export const ORG_LINKS_MAX = 500;
/** Most organizations a partner list names (C-1250). */
export const PARTNERS_MAX = 100;

/** The organization's setting (C-1250), off when the answer does not carry it. */
export function crossOrgSettings(org: Org): CrossOrgSettings {
  const v: Partial<CrossOrgSettings> | undefined = org.settings?.agent_links_cross_org;
  return { enabled: v?.enabled === true, partners: v?.partners ?? null, governance_gate: v?.governance_gate !== false };
}

/** The organization's agents' links with other organizations (C-1251): owners and admins. Under `["orgs"]`, so a settings change refetches it. */
export function useOrgAgentLinks(orgId: string) {
  return useQuery({
    queryKey: ["orgs", orgId, "agent-links"] as const,
    queryFn: () => unwrap(api.GET("/v1/orgs/{org}/agent-links", { params: { path: { org: orgId } } })),
    retry: retryUnlessClientError,
  });
}

/**
 * (C-1255, D-552) Every other organization's id and name whose name contains `q`, a page at a time, for owners and
 * admins choosing partners; each answer also names the partners already listed. Under `["orgs"]`, so a settings change
 * refetches it.
 */
export function usePartnerOrganizations(orgId: string, q: string, enabled = true) {
  return useInfiniteQuery({
    queryKey: ["orgs", orgId, "partner-organizations", q] as const,
    enabled,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET("/v1/orgs/{org}/partner-organizations", {
          params: { path: { org: orgId }, query: { q: q || undefined, cursor: pageParam } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    // The list stays while the next search is on its way.
    placeholderData: keepPreviousData,
    retry: retryUnlessClientError,
  });
}
