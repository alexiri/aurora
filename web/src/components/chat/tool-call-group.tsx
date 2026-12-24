"use client";

import { Fragment, useId, useState } from "react";

import { Badge } from "@/components/ui/badge";
import { WrenchIcon, ChevronDownIcon } from "@/components/ui/icons";
import { formatDuration, toolGroupSummary, type ToolCall } from "@/lib/chat/layout";

import { CallDetails, DisclosureButton, pairCalls, placeThinking, ThinkingRow, useTurnDetails, type CallPair } from "./tool-call-details";

const TONE = { ALLOW: "accent", HELD: "neutral", DENY: "danger", TOOL: "neutral" } as const;

/**
 * A turn's consecutive tool calls folded into one row: "Used N tools · total duration". Open while the turn
 * runs and collapsed once it ends. The summary says Deny when a policy denied a call and Failed when a call failed.
 * (P6-DETAILS) A call with stored details opens to its full input and output; one without has no control.
 */
export function ToolCallGroup({
  calls,
  running,
  convId,
  turnId,
  version = 0,
}: {
  calls: ToolCall[];
  running: boolean;
  convId: string;
  turnId: string;
  /** Counts the stream's `details.changed` for the turn. */
  version?: number;
}) {
  const sum = toolGroupSummary(calls);
  const [open, setOpen] = useState(running);
  // Follow the turn: open while it runs, fold when it ends (the person can still toggle in between).
  const [seen, setSeen] = useState(running);
  if (seen !== running) {
    setSeen(running);
    setOpen(running);
  }
  const finished = calls.filter((c) => c.ok !== null).length;
  // Who may not read details (403) gets no control and no note.
  const live = `${version}:${calls.length}:${finished}`;
  const details = useTurnDetails(convId, turnId, open, live);
  const byCall = pairCalls(details.data?.items ?? []);
  const thinking = placeThinking(details.data?.items ?? []).before;
  return (
    <details
      open={open}
      onToggle={(e) => setOpen((e.currentTarget as HTMLDetailsElement).open)}
      className="group max-w-chat-card rounded-control border border-line bg-surface text-sm dark:bg-canvas">
      <summary className="flex min-h-11 cursor-pointer list-none items-center gap-2 px-3 py-2 text-ink-2 md:min-h-9 [&::-webkit-details-marker]:hidden">
        <WrenchIcon aria-hidden="true" className="shrink-0" />
        <span className="min-w-0 flex-1 truncate">{sum.label}</span>
        {sum.hasDeny ? <Badge tone="danger">Deny</Badge> : null}
        {sum.hasFailed ? <Badge tone="danger">Failed</Badge> : null}
        <ChevronDownIcon aria-hidden="true" className="shrink-0 transition-transform group-open:rotate-180 motion-reduce:transition-none" />
      </summary>
      <ul className="divide-y divide-line border-t border-line">
        {calls.map((c) => {
          const before = thinking.get(c.callId);
          return (
            <Fragment key={c.callId}>
              {before ? (
                <li className="min-w-0 px-3">
                  <ThinkingRow convId={convId} blocks={before} />
                </li>
              ) : null}
              <CallRow call={c} convId={convId} detail={byCall.get(c.callId)} version={live} />
            </Fragment>
          );
        })}
      </ul>
      {details.data?.removed ? <Note>The details of this turn were removed by a redaction.</Note> : null}
      {details.data?.withheld ? <Note>No details from here on: the agent read a private chat in this conversation.</Note> : null}
      {details.data?.capped ? <Note>This turn reached the limit for details; the rest was not kept.</Note> : null}
    </details>
  );
}

function Note({ children }: { children: string }) {
  return <p className="border-t border-line px-3 py-2 text-xs text-muted">{children}</p>;
}

function CallRow({ call: c, convId, detail, version }: { call: ToolCall; convId: string; detail?: CallPair; version: string }) {
  const [shown, setShown] = useState(false);
  const panel = useId();
  return (
    <li className="min-w-0 px-3 py-2">
      <div className="flex min-w-0 items-start gap-2">
        <Badge tone={c.ok === false ? "danger" : TONE[c.decision]} className="mt-0.5 shrink-0">
          {c.ok === false && c.decision !== "DENY" ? "Failed" : c.decision}
        </Badge>
        <span className="min-w-0 flex-1 break-words font-mono text-xs text-ink-2">
          <span className="font-medium text-ink">{c.name}</span> {c.summary}
          {c.result ? <span className="text-muted"> — {c.result}</span> : null}
        </span>
        <span className="shrink-0 text-xs tabular-nums text-muted">
          {c.ok === null ? "running…" : c.durationMs !== null ? formatDuration(c.durationMs) : c.ok ? "done" : "failed"}
        </span>
        {detail ? (
          <DisclosureButton shown={shown} controls={panel} what={c.summary || c.name} onToggle={() => setShown((v) => !v)} />
        ) : null}
      </div>
      {detail && shown ? (
        <div id={panel} className="mt-2">
          <CallDetails convId={convId} input={detail.input} output={detail.output} version={version} />
        </div>
      ) : null}
    </li>
  );
}
