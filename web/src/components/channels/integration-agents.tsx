"use client";

import Link from "next/link";

import { ErrorState, Loading } from "@/components/states";
import { ItemList } from "@/components/ui/section";
import { useIntegrationAgents } from "@/lib/api/channels";
import { useOrg, useWorkspaces } from "@/lib/api/queries";
import { botText, channelsText, chatState } from "@/lib/chat-presence";
import { wsRoutes } from "@/lib/routes";

/**
 * (FIX-314, D-537, C-1231) The organization's agents on one connection: each with its link, workspace, bot, state and,
 * for the shared bot, how many channels it is bound in. Only this organization's agents come from the API, on a
 * connection every organization uses too (SEC-183 (3)).
 */
export function IntegrationAgents({
  orgId,
  orgName,
  integration,
  tracker = false,
}: {
  orgId: string;
  orgName: string;
  integration: { id: string; tenant_label: string };
  /** An issue tracker: an agent's own is an account, not a bot. */
  tracker?: boolean;
}) {
  const agents = useIntegrationAgents(orgId, integration.id);
  const slug = useOrg(orgId).data?.slug;
  // The agent's address needs its workspace's slug; an owner or admin lists every workspace.
  const workspaces = useWorkspaces(orgId);
  if (agents.isPending) return <Loading />;
  if (agents.isError) return <ErrorState error={agents.error} onRetry={() => void agents.refetch()} />;
  if (agents.data.items.length === 0) return <p className="text-sm text-ink-2">No agent of {orgName} is on it yet.</p>;
  return (
    <div className="space-y-1" data-testid="integration-agents">
      <h4 className="text-sm font-medium text-ink">Agents on it</h4>
      {/* Inside a connection's card: a list, not a second card. */}
      <ItemList aria-label={`Agents on ${integration.tenant_label}`} className="text-sm shadow-none">
        {agents.data.items.map((a) => {
          const ws = workspaces.data?.items.find((w) => w.id === a.workspace_id)?.slug;
          const state = chatState(a);
          const words = [a.workspace_name, botText(a.mode, a.handle, tracker), state.label, channelsText(a.mode, a.bindings_count)].filter(Boolean).join(" · ");
          return (
            <li key={a.agent_id} className="flex flex-wrap items-baseline gap-x-3 gap-y-1 px-3 py-2">
              {slug && ws ? (
                <Link href={wsRoutes(slug, ws).agent(a.agent_handle)}className="min-w-0 break-words font-medium text-ink underline-offset-2 hover:underline">
                  {a.agent_name}
                </Link>
              ) : (
                <span className="min-w-0 break-words font-medium text-ink">{a.agent_name}</span>
              )}
              <span className="min-w-0 break-words text-ink-2">{words}</span>
            </li>
          );
        })}
      </ItemList>
    </div>
  );
}
