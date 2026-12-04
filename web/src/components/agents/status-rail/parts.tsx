"use client";

import Link from "next/link";
import type { ReactNode } from "react";

import type { AgentPageId } from "@/components/agents/sections";
import { Button } from "@/components/ui/button";
import { StatusDot } from "@/components/ui/status-dot";
import { StatusLine } from "@/components/ui/status-line";
import { useDecideAction } from "@/lib/api/action-approvals";
import { countdown, isAlreadyDecided, useDecide, useNow } from "@/lib/api/approvals";
import { approvalAnchorId } from "@/components/chat/approval-card";
import { formatWhen } from "@/lib/format-date";
import { timelineWords } from "@/lib/labels";
import { timelineHref } from "@/lib/timeline-links";
import { cn } from "@/lib/utils";

import { sandboxLook, type AgentStatus, type NeedsItem, type OpenTurn } from "./status-data";

/** At most this many pending items are listed; more link to the Approvals page. */
export const NEEDS_LIMIT = 5;


/** Scrolls to the open conversation's inline card for `approvalId` and focuses it. Returns whether it was found. */
export function showApprovalInConversation(approvalId: string): boolean {
  const el = document.getElementById(approvalAnchorId(approvalId));
  if (!el) return false;
  el.scrollIntoView({ block: "center" });
  el.focus();
  return true;
}

/** A part's heading inside the expanded rail and the sheet (the collapsed strip shows only the icon). */
export function PartHeading({ icon, children, id, pending = false }: { icon: ReactNode; children: ReactNode; id: string; pending?: boolean }) {
  return (
    <h3 id={id} className="flex items-center gap-2 text-label font-semibold uppercase tracking-label text-muted">
      {/* Needs you carries its icon on a `pending-soft` tile (the board's Needs-you heading). */}
      <span aria-hidden="true" className={cn("inline-flex", pending && "size-6 items-center justify-center rounded-md bg-pending-soft text-pending-ink")}>
        {icon}
      </span>
      {children}
    </h3>
  );
}

// ---- Needs you -------------------------------------------------------------------------------------------------

function NeedsRow({
  item,
  wsId,
  openConversationId,
  now,
  onShow,
  base,
}: {
  item: NeedsItem;
  base: string;
  wsId: string;
  openConversationId: string | null;
  now: number;
  onShow: (approvalId: string) => void;
}) {
  const gatewayDecide = useDecide(wsId);
  const actionDecide = useDecideAction(wsId);
  const decide = item.kind === "gateway" ? gatewayDecide : actionDecide;
  // The inline approval card (gateway holds) already has the buttons: link to it instead of repeating them.
  const inline = item.kind === "gateway" && item.conversationId !== null && item.conversationId === openConversationId;
  const left = countdown(item.deadline, now);
  const send = (decision: "approve" | "deny") => {
    if (item.kind === "gateway") gatewayDecide.mutate({ id: item.id, decision });
    else actionDecide.mutate({ id: item.id, decision });
  };
  return (
    <li className="space-y-1.5 rounded-control border border-pending-line bg-pending-panel p-2.5 text-sm text-ink">
      <div className="flex items-baseline justify-between gap-2">
        <p className="min-w-0 truncate text-xs font-semibold text-pending-ink">{item.title ?? "Conversation"}</p>
        <span className="shrink-0 text-xs tabular-nums text-ink-2">{left === "expired" ? "Expired" : `${left} left`}</span>
      </div>
      <p className="break-words">{item.summary}</p>
      <p className="break-all font-mono text-xs text-ink-2">{item.requestLine}</p>
      {inline ? (
        <Button type="button" variant="outline" size="sm" onClick={() => onShow(item.id)}>
          Show in conversation
        </Button>
      ) : (
        <div className="flex gap-2">
          {item.readWhole ? (
            // (P6-CARD-4) This row shows no text of the request, so a proposed one is not allowed from here.
            <Button asChild variant="outline" size="sm">
              <Link href={`${base}/approvals?focus=${encodeURIComponent(item.id)}`}>Read it all to decide</Link>
            </Button>
          ) : (
            <Button type="button" variant="approve" size="sm" disabled={decide.isPending} onClick={() => send("approve")}>
              Allow once
            </Button>
          )}
          <Button type="button" variant="outline" size="sm" disabled={decide.isPending} onClick={() => send("deny")}>
            Block
          </Button>
        </div>
      )}
      {decide.error ? (
        <p role="alert" className="text-xs text-danger-ink">
          {isAlreadyDecided(decide.error) ? "Already decided." : "Could not record the decision."}
        </p>
      ) : null}
    </li>
  );
}

/** The pending items of this agent, soonest first (also the pop-over's and the sheet's body). */
export function NeedsYouList({
  needs,
  loading,
  wsId,
  base,
  openConversationId,
  onShow,
}: {
  needs: NeedsItem[];
  loading: boolean;
  wsId: string;
  base: string;
  openConversationId: string | null;
  onShow: (approvalId: string) => void;
}) {
  const now = useNow(1000);
  if (loading) return <p className="text-sm text-muted">Loading…</p>;
  if (needs.length === 0) return <p className="text-sm text-ink-2">Nothing is waiting for you.</p>;
  const shown = needs.slice(0, NEEDS_LIMIT);
  const more = needs.length - shown.length;
  return (
    <div className="space-y-2">
      <ul className="space-y-2">
        {shown.map((n) => (
          <NeedsRow key={n.key} item={n} wsId={wsId} base={base} openConversationId={openConversationId} now={now} onShow={onShow} />
        ))}
      </ul>
      {more > 0 ? (
        <Link href={`${base}/approvals`} className="block text-sm text-link underline">
          {more} more on Approvals
        </Link>
      ) : null}
    </div>
  );
}

// ---- Doing now -------------------------------------------------------------------------------------------------

export function DoingNow({
  working,
  open,
  openConversation,
  titleOf,
  onSelect,
}: {
  working: AgentStatus["working"];
  open: OpenTurn;
  openConversation: { id: string; title: string } | null;
  titleOf: (c: AgentStatus["working"][number]) => string;
  onSelect: (id: string) => void;
}) {
  const rows = working.map((c) => ({
    id: c.id,
    title: titleOf(c),
    // The open conversation's running tool comes from its stream.
    text: openConversation?.id === c.id && open.line ? open.line : "working",
  }));
  // The open conversation can be mid-turn before the list has caught up.
  if (openConversation && open.active && !rows.some((r) => r.id === openConversation.id)) {
    rows.unshift({ id: openConversation.id, title: openConversation.title, text: open.line ?? "working" });
  }
  if (rows.length === 0) return <p className="text-sm text-ink-2">Idle</p>;
  return (
    <ul className="space-y-1">
      {rows.map((r) => (
        <li key={r.id}>
          <button
            type="button"
            onClick={() => onSelect(r.id)}
            className="flex min-h-9 w-full min-w-0 items-center gap-2 rounded-control px-2 py-1 text-left text-sm text-ink hover:bg-subtle"
          >
            <StatusDot tone="accent" className="shrink-0">
              <span className="sr-only">Working</span>
            </StatusDot>
            <span className="min-w-0 truncate">
              {r.title} · {r.text}
            </span>
          </button>
        </li>
      ))}
    </ul>
  );
}

// ---- What <Agent> did ------------------------------------------------------------------------------------------

const didDot = { neutral: "bg-muted", accent: "bg-accent", pending: "bg-pending-ink", danger: "bg-danger-ink" } as const;

/**
 * (P5-REFINE-11, D-415) "What <Agent> did": the last five timeline rows as sentences, each a link to its target, "All" to the
 * workspace Activity filtered to the agent. The rows come from the agent's timeline feed and its stream (`useAgentStatus`):
 * a new row appears on top and an in-progress row turns into its outcome in place.
 */
export function WhatItDid({ status, activityHref, base, agentBase }: { status: AgentStatus; activityHref: string; base: string; agentBase: string }) {
  const now = useNow(30_000);
  return (
    <div className="space-y-2">
      {status.didLoading ? <p className="text-sm text-muted">Loading…</p> : null}
      {status.didError ? <p className="text-sm text-danger-ink">Could not load what it did.</p> : null}
      {!status.didLoading && !status.didError && status.did.length === 0 ? <p className="text-sm text-ink-2">Nothing yet.</p> : null}
      {status.did.length > 0 ? (
        <ul className="space-y-2" data-testid="rail-did">
          {status.did.map((item) => {
            const w = timelineWords(item);
            const href = timelineHref(item, { base, agentBase });
            const body = (
              <>
                <span aria-hidden="true" className={cn("mt-1.5 inline-block size-2 shrink-0 rounded-full", didDot[w.tone])} />
                <span className="min-w-0 flex-1">
                  <span className="block break-words text-sm text-ink">{w.title}</span>
                  <span className="block break-words text-xs text-muted">
                    {w.meta ? `${w.meta} · ` : ""}
                    {formatWhen(item.at, { now })}
                  </span>
                </span>
              </>
            );
            return (
              <li key={item.id}>
                {href ? (
                  <Link href={href} className="flex min-w-0 items-start gap-2 rounded-control hover:bg-subtle">
                    {body}
                  </Link>
                ) : (
                  <div className="flex min-w-0 items-start gap-2">{body}</div>
                )}
              </li>
            );
          })}
        </ul>
      ) : null}
      <Link href={activityHref} aria-label="All activity" className="block text-sm text-link underline">
        All
      </Link>
    </div>
  );
}

// ---- Computer ---------------------------------------------------------------------------------------------------

/**
 * (P5-REFINE-11, rec 3) The Computer is one line under Doing now: "On its computer · <state> · Open", the link opening the
 * Computer tab (Terminal, Files and SSH are pages of that tab). The state in words: Awake, Asleep, Starting its computer…,
 * Couldn't start.
 */
export function ComputerLine({
  agentName = "the agent",
  sandbox,
  onNavigate,
}: {
  agentName?: string;
  sandbox: AgentStatus["sandbox"];
  onNavigate: (page: AgentPageId) => void;
}) {
  const look = sandbox ? sandboxLook(sandbox) : null;
  return (
    <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1 text-sm text-ink-2" data-testid="computer-line">
      <span>On its computer</span>
      {sandbox ? (
        <StatusLine tone={look?.tone === "danger" ? "fail" : sandbox.state === "running" ? "ok" : "idle"} className="w-auto" data-testid="rail-computer-state">
          {sandbox.state === "running"
            ? "Awake"
            : sandbox.state === "starting"
              ? "Starting its computer…"
              : sandbox.state === "failed"
                ? `Couldn't start${sandbox.failure_message ? `: ${sandbox.failure_message}` : ""}`
                : "Asleep"}
        </StatusLine>
      ) : null}
      <button type="button" aria-label={`Open ${agentName}'s computer`} className="text-link underline" onClick={() => onNavigate("computer")}>
        Open
      </button>
    </div>
  );
}
