"use client";

/** (P6-CHL-3, `14 §16`) Why an agent is silent: a closed channel's line, and the rule in force for the agent. */
import Link from "next/link";
import { useState } from "react";

import { ErrorState, Loading } from "@/components/states";
import { AttentionChip } from "@/components/ui/attention-chip";
import { Badge } from "@/components/ui/badge";
import { Fold } from "@/components/ui/fold";
import { useEffectiveChannelRules, type Closed, type RuleLevel } from "@/lib/api/channel-rules";
import { useOrg, useSession, useWorkspace } from "@/lib/api/queries";
import { channelName, closedText, effectiveLimitText, entryLevelText } from "@/lib/channel-rules";
import { adminRoutes, orgRoutes, wsRoutes } from "@/lib/routes";

import type { RulePlatform } from "./where-agents-answer";

/**
 * The page where a level's rules are edited, when this viewer may open it; `null` otherwise, and for the agent's own
 * level (its card is on the agent's chats).
 */
export function useRuleLevelHref(orgId: string | undefined, wsId: string | undefined): (level: RuleLevel | null | undefined) => string | null {
  const session = useSession();
  const org = useOrg(orgId);
  const workspace = useWorkspace(wsId);
  return (level) => {
    if (level === "instance") return session.data?.user?.is_instance_admin ? adminRoutes.chatPlatforms() : null;
    const slug = org.data?.slug;
    if (level === "org") return slug && (org.data?.my_role === "owner" || org.data?.my_role === "admin") ? orgRoutes(slug).chatPlatforms() : null;
    if (level === "workspace") {
      return slug && workspace.data?.my_role === "owner" ? wsRoutes(slug, workspace.data.slug).settings("general") : null;
    }
    return null;
  };
}

/** **Not answering**, and why in one line, which links to the level's page where the viewer may open it. */
export function ClosedLine({ id, closed, space, agentName, href }: { id: string; closed: Closed; space: string; agentName: string; href: string | null }) {
  const reason = closedText(closed, { space, agent: agentName });
  return (
    <div className="flex basis-full flex-wrap items-center gap-x-2 gap-y-1" data-testid="binding-closed">
      {/* Amber only where this person has something to open; otherwise the plain warning. */}
      {href ? <AttentionChip actionId={id}>Not answering</AttentionChip> : <Badge tone="danger">Not answering</Badge>}
      {href ? (
        <Link id={id} href={href} className="min-w-0 break-words text-link underline underline-offset-2">
          {reason}
        </Link>
      ) : (
        <span className="min-w-0 break-words text-ink-2">{reason}</span>
      )}
    </div>
  );
}

/** "Where <Agent> answers": the limit in force and the entries of the four levels that apply to the agent. */
export function AgentEffectiveRules({ agentId, agentName, platforms }: { agentId: string; agentName: string; platforms: RulePlatform[] }) {
  const [open, setOpen] = useState(false);
  const reads = useEffectiveChannelRules(
    agentId,
    platforms.map((p) => p.id),
    open,
  );
  // The limit is the same on every platform that has one.
  const limit = platforms.map((p, i) => (p.tracker ? undefined : reads[i]?.data?.max_members)).find(Boolean);
  return (
    <Fold summary={`Where ${agentName} answers`} onToggle={setOpen} data-testid="agent-effective-rules">
      {open ? (
        <div className="space-y-3 pt-3">
          {limit ? <p className="text-ink-2">{effectiveLimitText(limit, agentName)}</p> : null}
          {platforms.map((p, i) => {
            const read = reads[i];
            return (
              <div key={p.id} className="space-y-1">
                <h4 className="min-w-0 break-words font-medium text-ink">
                  {p.name} · {p.tenantLabel}
                </h4>
                {!read || read.isPending ? (
                  <Loading />
                ) : read.isError ? (
                  <ErrorState error={read.error} onRetry={() => void read.refetch()} />
                ) : !read.data.entries ? (
                  // Not told is not "none".
                  <p className="text-ink-2">{"The rules couldn't be read."}</p>
                ) : read.data.entries.length === 0 ? (
                  <p className="text-ink-2">No channel is blocked or on a list of allowed channels.</p>
                ) : (
                  <ul aria-label={`Channel rules on ${p.name} · ${p.tenantLabel}`} className="space-y-1">
                    {read.data.entries.map((r) => (
                      <li key={r.id} className="flex flex-wrap items-center gap-x-2 gap-y-1">
                        <span className="min-w-0 break-all text-ink">{channelName(r.space_label, p.tracker)}</span>
                        <Badge tone={r.effect === "allow" ? "accent" : "danger"}>{r.effect === "allow" ? "Allowed" : "Blocked"}</Badge>
                        <span className="text-ink-2">{entryLevelText(r.level, agentName)}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            );
          })}
        </div>
      ) : null}
    </Fold>
  );
}
