"use client";

import { useQuery } from "@tanstack/react-query";

import { api } from "./client";
import { retryUnlessClientError } from "./errors";
import { fetchAllPages, PAGE_LIMIT } from "./paging";
import type { components } from "./schema";
import { unwrap } from "./unwrap";

/** (FIX-375, D-596, C-1278 (3)) One hosted agent's computer in an organization: its clock, nothing of its turns. */
export type OrgComputer = components["schemas"]["OrgComputer"];
export type OrgComputersSort = "last_used" | "removal" | "name" | "size";
/** (C-1278 (4)) One workspace's computers in aggregate: no agent, no person. */
export type AdminComputersRow = components["schemas"]["AdminComputersRow"];
export type AdminComputersSort = "oldest_unused" | "next_removal" | "computers" | "size";

/** The organization's computers (owners and admins), every page, in the chosen order. */
export function useOrgComputers(orgId: string | undefined, sort: OrgComputersSort) {
  return useQuery({
    queryKey: ["orgs", orgId, "computers", sort] as const,
    queryFn: () =>
      fetchAllPages((cursor) =>
        unwrap(api.GET("/v1/orgs/{org}/computers", { params: { path: { org: orgId ?? "" }, query: { sort, limit: PAGE_LIMIT, cursor } } })),
      ),
    enabled: !!orgId,
    retry: retryUnlessClientError,
  });
}

/** Every workspace's saved-files totals (instance administrators), with the instance totals of the first page. */
export function useAdminComputers(sort: AdminComputersSort) {
  return useQuery({
    queryKey: ["admin", "computers", sort] as const,
    queryFn: () => fetchAllPages((cursor) => unwrap(api.GET("/v1/admin/computers", { params: { query: { sort, limit: PAGE_LIMIT, cursor } } }))),
    retry: retryUnlessClientError,
  });
}
