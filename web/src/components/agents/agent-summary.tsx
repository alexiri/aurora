"use client";

import Link from "next/link";
import { useQueries } from "@tanstack/react-query";
import { useMemo } from "react";

import { Loading, ErrorState } from "@/components/states";
import { useAccounts, type Account } from "@/lib/api/accounts";
import { appKeys } from "@/lib/api/apps";
import { api } from "@/lib/api/client";
import { unwrap } from "@/lib/api/unwrap";
import { useEffectiveGovernance } from "@/lib/api/governance";
import { useGrants, useInternetAccess } from "@/lib/api/policy";
import { agentSummary, LIMIT_THAT } from "@/lib/summary/agent";
import { internetAccessOf, type InternetAccess } from "@/lib/summary/internet";

/**
 * The workspace's Internet access for the sentences (C-986): the **published** rules and defaults, which every member of
 * the workspace reads (FIX-164, C-1020), and the limits above, which every member reads (effective governance).
 * `access` is `null` while they load or when either cannot be read; the summary then says nothing about websites rather
 * than guess.
 */
export function useWorkspaceInternet(wsId: string, orgId: string): { access: InternetAccess | null; pending: boolean } {
  const published = useInternetAccess(wsId);
  const eff = useEffectiveGovernance(orgId);
  const access = useMemo(() => {
    if (!published.data || !eff.data) return null;
    const e = eff.data.egress;
    return internetAccessOf(published.data, e.posture.value === "credentialed_only", e.baseline_allowlist.length + e.org_allowlist.length);
  }, [published.data, eff.data]);
  return { access, pending: published.isPending || eff.isPending };
}

/**
 * One agent's summary of what it can do (`14 §8`, C-986, D-350): the same sentences on Welcome, at the top of the agent's
 * Access tab and on the workspace Overview. Computed from real state, nothing stored.
 */
/**
 * (P6-GL2-4C, C-1260) For each account whose role changes without asking: the names of the role's tools that still ask
 * (`compiled.asks` of the grant, named from the app's tools). Read only when the agent's grants and the apps can be read;
 * absent data says nothing.
 */
function useStillAsking(agentId: string, accounts: Account[] | undefined): Map<string, string[]> {
  const grants = useGrants(agentId);
  const acting = useMemo(
    () => (grants.data?.connections ?? []).filter((g) => g.mode === "role" && g.ask_changes === false && (g.compiled?.asks ?? []).length > 0),
    [grants.data],
  );
  const appOf = (connId: string) => accounts?.find((a) => a.ref.id === connId)?.app?.app_id;
  const appIds = [...new Set(acting.map((g) => appOf(g.connection_id)).filter((x): x is string => !!x))];
  const apps = useQueries({
    queries: appIds.map((id) => ({
      queryKey: appKeys.app(id, undefined),
      queryFn: () => unwrap(api.GET("/v1/apps/{app}", { params: { path: { app: id }, query: {} } })),
      retry: false,
    })),
  });
  return useMemo(() => {
    const out = new Map<string, string[]>();
    for (const g of acting) {
      const idx = appIds.indexOf(appOf(g.connection_id) ?? "");
      const tools = apps[idx]?.data?.tools ?? [];
      const names = (g.compiled?.asks ?? []).map((id) => tools.find((t) => t.id === id)).filter((t) => t?.group === "write").map((t) => t!.name);
      if (names.length > 0) out.set(g.connection_id, names);
    }
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [acting, accounts, ...apps.map((a) => a.data)]);
}

export function AgentSummary({
  wsId,
  orgId,
  agent,
  className,
  welcome,
}: {
  wsId: string;
  orgId: string;
  agent: { id: string; name: string };
  className?: string;
  /** Welcome's variant of the reach clause (firstday-5): `limitHref` is Internet access, for owners only. */
  welcome?: { limitHref?: string };
}) {
  const accounts = useAccounts({ kind: "workspace", id: wsId, agentId: agent.id });
  const internet = useWorkspaceInternet(wsId, orgId);
  const still = useStillAsking(agent.id, accounts.data?.items);
  const sentences = useMemo(
    () => (accounts.data ? agentSummary({ agent: agent.name, agentId: agent.id, accounts: accounts.data.items, internet: internet.access, welcome: welcome ? { canLimit: !!welcome.limitHref } : undefined, asking: still }) : []),
    [accounts.data, agent.id, agent.name, internet.access, welcome, still],
  );
  if (accounts.isError) return <ErrorState error={accounts.error} onRetry={() => void accounts.refetch()} />;
  if (accounts.isPending || internet.pending) return <Loading />;
  return (
    <div className={className} data-testid="agent-summary">
      <p>{welcome?.limitHref ? withLimitLink(sentences.join(" "), welcome.limitHref) : sentences.join(" ")}</p>
    </div>
  );
}

/** Welcome: "you can limit that" is a link to Internet access. */
function withLimitLink(text: string, href: string) {
  const at = text.indexOf(LIMIT_THAT);
  if (at < 0) return text;
  return (
    <>
      {text.slice(0, at)}
      <Link href={href} className="font-medium text-link underline">
        {LIMIT_THAT}
      </Link>
      {text.slice(at + LIMIT_THAT.length)}
    </>
  );
}
