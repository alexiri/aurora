"use client";

import { useQuery } from "@tanstack/react-query";

import { api } from "./client";
import { retryUnlessClientError } from "./errors";
import { fetchAllPages, PAGE_LIMIT } from "./paging";
import { useMe, type Org } from "./queries";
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

export interface OrgChoice {
  id: string;
  name: string;
}

/**
 * The organizations a partner list can be filled from: the ones the viewer belongs to, and for an administrator of this
 * Aurora every organization. The API has no other way to name an organization.
 */
export function useOrgChoices() {
  const me = useMe();
  const all = me.data?.user.is_instance_admin === true;
  return useQuery({
    queryKey: ["orgs", "partner-choices", all] as const,
    enabled: !me.isPending,
    retry: retryUnlessClientError,
    queryFn: async (): Promise<OrgChoice[]> => {
      const page = all
        ? await fetchAllPages((cursor) => unwrap(api.GET("/v1/admin/orgs", { params: { query: { limit: PAGE_LIMIT, cursor } } })))
        : await fetchAllPages((cursor) => unwrap(api.GET("/v1/orgs", { params: { query: { limit: PAGE_LIMIT, cursor } } })));
      return page.items.map((o) => ({ id: o.id, name: o.name }));
    },
  });
}
