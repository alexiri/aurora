"use client";

import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";

import { Avatar } from "@/components/agent-avatar";
import { Altitude } from "@/components/ui/altitude";
import { Markdown } from "@/components/ui/markdown";
import { RedactDialog } from "@/components/agents/conversation-actions";
import { Badge } from "@/components/ui/badge";
import { CheckIcon, ChevronDownIcon, CopyIcon, MoreIcon, ReplyIcon, WrenchIcon } from "@/components/ui/icons";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { ApiError } from "@/lib/api/client";
import type { TranscriptEvent } from "@/lib/api/conversations";
import { chatApi } from "@/lib/api/conversations";
import { useWorkspace } from "@/lib/api/queries";
import { isEmergencyReader } from "@/lib/emergency";
import { newIdempotencyKey } from "@/lib/chat/idempotency";
import { clockTime, type Block, type Row, type ToolCall } from "@/lib/chat/layout";
import { activeTurnId, MODEL_CONNECTION_CODE, type TranscriptState } from "@/lib/chat/transcript";
import { cn } from "@/lib/utils";

import { ActionApprovalNote, ApprovalCard } from "./approval-card";
import { AttachmentCard } from "./attachments";
import { AutomationMessage, automationDisplay } from "./automation-message";
import { excerptOf, useChatActions } from "./chat-actions";
import { MemoryCard } from "./memory-card";
import { QuoteStrip, quoteOf } from "./quote-strip";
import { ErrorBlock, RestartComputer, RetryStart, isRetryableCode } from "./status-rows";
import { ToolCallGroup } from "./tool-call-group";
import { TurnThinking } from "./tool-call-details";
import type { AgentIdent } from "./types";

const s = (v: unknown): string => (typeof v === "string" ? v : "");

/** (FIX-253, part B) The summary line of the after-the-turn fold: the count, in words. */
const afterTurnSummary = (texts: string[], calls: ToolCall[]): string => {
  const n = texts.length + calls.length;
  const steps = `${n} ${n === 1 ? "step" : "steps"}`;
  if (calls.length === 0) return `Wrote something · ${steps}`;
  if (texts.length === 0) return `Used ${calls.length} ${calls.length === 1 ? "tool" : "tools"} · ${steps}`;
  return `Worked · ${steps}`;
};

/**
 * (FIX-253, part B) What the agent's harness child did after the turn ended, folded under
 * "Worked after the turn": the reader sees one muted line with the count; opening it shows the
 * child's own text and tool calls (masked when they were recorded). A `<details>` fold, so the
 * row is keyboard-reachable and its label reads closed or open.
 */
function AfterTurnFold({ texts, calls }: { texts: string[]; calls: ToolCall[] }) {
  return (
    <details
      data-testid="after-turn"
      className="max-w-chat-card rounded-control border border-line bg-surface text-sm dark:bg-canvas">
      <summary className="flex min-h-11 cursor-pointer list-none items-center gap-2 px-3 py-2 text-ink-2 md:min-h-9 [&::-webkit-details-marker]:hidden">
        <WrenchIcon aria-hidden="true" className="shrink-0" />
        <span className="min-w-0 flex-1 truncate">
          Worked after the turn · {afterTurnSummary(texts, calls)}
        </span>
        <ChevronDownIcon aria-hidden="true" className="shrink-0 transition-transform group-open:rotate-180 motion-reduce:transition-none" />
      </summary>
      <div className="flex flex-col gap-2 border-t border-line px-3 py-2">
        {texts.map((t, i) => (
          <div key={i} className="text-sm text-ink-2">
            <Markdown source={t} />
          </div>
        ))}
        <ul className="divide-y divide-line">
          {calls.map((c) => (
            <li key={c.callId} className="flex min-w-0 items-start gap-2 py-2">
              <Badge tone={c.ok === false ? "danger" : "neutral"} className="mt-0.5 shrink-0">
                {c.ok === false ? "Failed" : "Tool"}
              </Badge>
              <span className="min-w-0 flex-1 break-words font-mono text-xs text-ink-2">
                <span className="font-medium text-ink">{c.name}</span> {c.summary}
                {c.result ? <span className="text-muted"> — {c.result}</span> : null}
              </span>
            </li>
          ))}
        </ul>
      </div>
    </details>
  );
}

const noSubscribe = () => () => undefined;

const iconButton = "inline-flex size-11 items-center justify-center rounded-control text-ink-2 hover:bg-subtle hover:text-ink md:size-8";

/**
 * The small toolbar at a bubble's top corner: Copy message and a "More message actions" menu with Redact…
 * It shows on hover, on focus within, and when the message is tapped (`shown`). It stays in the tab order
 * while hidden, so keyboard users reach it by tabbing into the message.
 */
function MessageToolbar({
  convId,
  seq,
  text,
  shown,
  side,
  author,
}: {
  convId: string;
  seq: number;
  text: string;
  shown: boolean;
  side: "person" | "agent";
  /** Who wrote it: named in the reply bar. */
  author: string;
}) {
  const actions = useChatActions();
  const [redact, setRedact] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [linked, setLinked] = useState(false);
  // The clipboard API is missing on insecure origins: hide the item rather than ship a broken one.
  const canCopy = useSyncExternalStore(
    noSubscribe,
    () => typeof navigator !== "undefined" && !!navigator.clipboard?.writeText,
    () => false,
  );
  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1500);
    return () => window.clearTimeout(t);
  }, [copied]);
  useEffect(() => {
    if (!linked) return;
    const t = window.setTimeout(() => setLinked(false), 1500);
    return () => window.clearTimeout(t);
  }, [linked]);

  return (
    <>
      <div
        role="toolbar"
        aria-label="Message actions"
        className={cn(
          // From 768 px: at the bubble's top-right corner, its bottom edge 4 px into the bubble (the top padding, never
          // the text); an agent's 8 px further out, the person's flush (the bubble ends at the column's edge).
          // Below 768 px: under the bubble, in flow, while shown, hovered or focused; hidden it is out of flow (no gap
          // under every bubble) but still in the tab order.
          // (Hidden below 768 px it is out of flow at the bubble's bottom edge, so it adds no scroll height under the last message.)
          "absolute bottom-0 right-0 z-10 flex rounded-control border border-line bg-surface text-ink shadow-card dark:bg-canvas md:bottom-full md:translate-y-1",
          side === "agent" && "md:-right-2",
          "max-md:mt-1 max-md:self-end max-md:group-focus-within/msg:static max-md:group-hover/msg:static",
          // No fade: a focused control must never be (even briefly) invisible. The menu keeps it shown while open,
          // because focus then sits in the portalled menu.
          shown || menuOpen
            ? "opacity-100 max-md:static"
            : "pointer-events-none opacity-0 focus-within:pointer-events-auto focus-within:opacity-100 group-focus-within/msg:pointer-events-auto group-focus-within/msg:opacity-100 group-hover/msg:pointer-events-auto group-hover/msg:opacity-100",
        )}>
        {actions.reply ? (
          <button
            type="button"
            className={cn(iconButton, "max-md:w-auto max-md:gap-1.5 max-md:px-3")}
            aria-label="Reply"
            onClick={() => actions.reply?.({ seq, author, excerpt: excerptOf(text) })}>
            <ReplyIcon aria-hidden="true" />
            <span aria-hidden="true" className="text-sm md:hidden">
              Reply
            </span>
          </button>
        ) : null}
        {canCopy ? (
          <button
            type="button"
            className={iconButton}
            aria-label={copied ? "Copied" : "Copy message"}
            onClick={() =>
              void navigator.clipboard.writeText(text).then(
                () => setCopied(true),
                () => undefined,
              )
            }>
            {copied ? <CheckIcon aria-hidden="true" /> : <CopyIcon aria-hidden="true" />}
          </button>
        ) : null}
        <Menu modal={false} onOpenChange={setMenuOpen}>
          <MenuTrigger asChild>
            <button type="button" className={iconButton} aria-label="More message actions">
              <MoreIcon aria-hidden="true" />
            </button>
          </MenuTrigger>
          <MenuContent align="end">
            {canCopy ? (
              <MenuItem
                onSelect={() =>
                  void navigator.clipboard.writeText(actions.link(seq)).then(
                    () => setLinked(true),
                    () => undefined,
                  )
                }>
                {linked ? "Link copied" : "Copy link"}
              </MenuItem>
            ) : null}
            <Altitude id="chat.redact" level="expert">
              <MenuItem onSelect={() => setRedact(true)}>Remove this message&apos;s content…</MenuItem>
            </Altitude>
          </MenuContent>
        </Menu>
      </div>
      <RedactDialog convId={convId} seq={seq} open={redact} onOpenChange={setRedact} />
    </>
  );
}

function Bubble({
  ev,
  state,
  convId,
  side,
  author,
}: {
  ev: TranscriptEvent;
  state: TranscriptState;
  convId: string;
  side: "person" | "agent";
  author: string;
}) {
  const [shown, setShown] = useState(false);
  const actions = useChatActions();
  const p = ev.payload;
  const text = s(p.text);
  const quote = quoteOf(p);
  // (P5-REFINE-14, C-1079) A schedule or webhook turn carries what people read; the turn's own text (the safety wrapper) is not shown.
  const display = side === "person" ? automationDisplay(p) : null;
  const attachments = side === "person" && Array.isArray(p.attachments) ? (p.attachments as unknown[]).map(s).filter(Boolean) : [];
  // (FIX-378, D-599) What the agent wrote before a later tool call: kept in order, quieter than the answer (muted
  // smaller text on a rule instead of the answer bubble). The toolbar (reply, copy, link) still works on it.
  const interim = side === "agent" && p.interim === true;
  return (
    // `w-full`: the row spans the column, so the bubble's percentage max-width is measured against the chat
    // column. In the person column (`items-end`) a shrink-to-fit row made 80 % mean "80 % of the text's own
    // width", wrapping "hi" into "h / i".
    <div
      data-seq={ev.seq || undefined}
      data-testid={interim ? "interim-message" : undefined}
      onKeyDown={(e) => {
        // R on a focused message (or one of its controls) replies to it.
        if (
          actions.reply &&
          (e.key === "r" || e.key === "R") &&
          !e.ctrlKey &&
          !e.metaKey &&
          !e.altKey &&
          ev.seq &&
          !(e.target instanceof HTMLTextAreaElement || e.target instanceof HTMLInputElement)
        ) {
          e.preventDefault();
          actions.reply({ seq: ev.seq, author, excerpt: excerptOf(text) });
        }
      }}
      className={cn("group/msg flex w-full", side === "person" ? "justify-end" : "justify-start")}>
      {/* The message's box: shrinks to the bubble, at most 80 % of the row; the toolbar is placed against it. */}
      <div className="relative flex min-w-0 max-w-bubble flex-col">
        <div
          onClick={() => setShown((v) => !v)}
          className={cn(
            // Own width: the in-flow toolbar below 768 px must not stretch the bubble.
            // `max-w-full`: a self-aligned item is content-sized, so a wide table would widen it past the box.
            "min-w-0 max-w-full space-y-2 break-words",
            interim ? "border-l-2 border-line py-1 pl-3 text-xs text-ink-2" : "px-3.5 py-2.5 text-sm",
            side === "person" ? "self-end" : "self-start",
            interim
              ? null
              : side === "person"
                ? "rounded-card rounded-tr-tail bg-bubble text-bubble-ink"
                : "rounded-card rounded-tl-tail bg-subtle text-ink",
          )}>
          {quote ? <QuoteStrip quote={quote} onJump={actions.jump} side={side} /> : null}
          {display && side === "person" ? (
            <AutomationMessage display={display} ts={ev.ts} text={display.kind === "schedule" ? text : undefined} />
          ) : text.trim() ? (
            <Markdown source={text} breaks={side === "person"} />
          ) : null}
          {attachments.map((id) => (
            <AttachmentCard key={id} id={id} purged={state.purged?.[id]} />
          ))}
        </div>
        {ev.seq ? <MessageToolbar convId={convId} seq={ev.seq} text={text} shown={shown} side={side} author={author} /> : null}
      </div>
    </div>
  );
}

/** An agent's file with the message toolbar (Reply, Copy link, Redact…) and the `data-seq` jump anchor. */
function FileMessage({
  seq,
  convId,
  name,
  caption,
  author,
  children,
}: {
  seq: number;
  convId: string;
  name: string;
  caption: string;
  author: string;
  children: ReactNode;
}) {
  const [shown, setShown] = useState(false);
  const actions = useChatActions();
  const text = [name, caption].filter(Boolean).join("\n");
  return (
    <div
      data-seq={seq}
      onClick={() => setShown((v) => !v)}
      onKeyDown={(e) => {
        if (actions.reply && (e.key === "r" || e.key === "R") && !e.ctrlKey && !e.metaKey && !e.altKey) {
          e.preventDefault();
          actions.reply({ seq, author, excerpt: excerptOf(text) });
        }
      }}
      className="group/msg flex w-full justify-start">
      <div className="relative flex min-w-0 max-w-bubble flex-col">
        <div className="min-w-0 max-w-full self-start">{children}</div>
        <MessageToolbar convId={convId} seq={seq} text={text} shown={shown} side="agent" author={author} />
      </div>
    </div>
  );
}

/**
 * (P6-DETAILS) The turn whose answer this is, once it ended: its last text that is not an interim one. The
 * thinking behind it shows above it.
 */
function finalAnswerOf(ev: TranscriptEvent, state: TranscriptState): string | null {
  const turnId = s(ev.payload.turn_id);
  if (ev.type !== "text" || ev.payload.interim === true || !turnId || activeTurnId(state) === turnId) return null;
  const last = state.events.findLast((e) => e.type === "text" && e.payload.interim !== true && e.payload.turn_id === turnId);
  return last?.seq === ev.seq ? turnId : null;
}

function BlockView({
  block,
  state,
  wsId,
  base,
  convId,
  side,
  agent,
  author,
}: {
  author: string;
  block: Block;
  state: TranscriptState;
  wsId: string;
  base: string;
  convId: string;
  side: "person" | "agent";
  /**
   * The agent of the chat, when known (the Chat tab passes it): enables **Retry now** (C-615; not for a frozen agent)
   * and the memory card's actions.
   */
  agent?: AgentIdent;
}) {
  const agentId = agent?.id;
  const frozen = agent?.frozen;
  switch (block.kind) {
    case "bubble": {
      const bubble = <Bubble ev={block.ev} state={state} convId={convId} side={side} author={author} />;
      const turnId = finalAnswerOf(block.ev, state);
      return turnId ? (
        <>
          <TurnThinking convId={convId} turnId={turnId} version={state.details?.[turnId]} />
          {bubble}
        </>
      ) : (
        bubble
      );
    }
    case "tools":
      return (
        <ToolCallGroup
          calls={block.calls}
          running={block.running}
          convId={convId}
          turnId={block.turnId}
          version={state.details?.[block.turnId]}
        />
      );
    case "after_turn":
      return <AfterTurnFold texts={block.texts} calls={block.calls} />;
    case "memory":
      return <MemoryCard ev={block.ev} state={state} wsId={wsId} base={base} agent={agent} />;
    case "approval":
      return block.ev.type === "approval.pending" ? (
        <ApprovalCard ev={block.ev} state={state} wsId={wsId} />
      ) : (
        <ActionApprovalNote summary={s(block.ev.payload.summary)} wsId={wsId} />
      );
    case "attachment": {
      const p = block.ev.payload;
      const id = s(p.attachment_id);
      const card = (
        <AttachmentCard
          id={id}
          purged={state.purged?.[id]}
          filename={s(p.filename)}
          contentType={s(p.content_type)}
          size={typeof p.size === "number" ? p.size : typeof p.size_bytes === "number" ? p.size_bytes : undefined}
        />
      );
      // An agent's file can be replied to and linked like a message (C-725).
      return block.ev.seq && side === "agent" ? (
        <FileMessage seq={block.ev.seq} convId={convId} name={s(p.filename)} caption={s(p.caption)} author={author}>
          {card}
        </FileMessage>
      ) : (
        card
      );
    }
    case "error": {
      const p = block.ev.payload;
      const turnId = s(p.turn_id);
      const retryProps = agentId && turnId && !frozen ? { agentId, turnId, convId, state } : null;
      if (block.ev.type === "error") {
        const code = s(p.code);
        return retryProps ? (
          <TurnErrorWithRetry code={code} message={s(p.message)} detail={s(p.detail)} base={base} wsId={wsId} agentName={agent?.name} {...retryProps} />
        ) : (
          <TurnError code={code} message={s(p.message)} detail={s(p.detail)} base={base} wsId={wsId} agentId={agentId} agentName={agent?.name} />
        );
      }
      const code = s(p.error_code);
      return retryProps ? (
        <TurnErrorWithRetry code={code} base={base} wsId={wsId} agentName={agent?.name} {...retryProps} />
      ) : (
        <TurnError code={code} base={base} wsId={wsId} agentId={agentId} agentName={agent?.name} />
      );
    }
  }
}

/** The error block, with the owner-only links ("Agent access") decided from the caller's role in the workspace. */
function TurnError({
  code,
  message,
  detail,
  base,
  wsId,
  agentId,
  agentName,
}: {
  code: string;
  message?: string;
  detail?: string;
  base: string;
  wsId: string;
  agentId?: string;
  agentName?: string;
}) {
  const ws = useWorkspace(wsId);
  return <ErrorBlock code={code} message={message} detail={detail} base={base} agentId={agentId} agentName={agentName} canOwn={ws.data?.my_role === "owner"} />;
}

/** The error block with **Retry now** (FIX-029, C-615): the chat's start-failure codes, agent-side. */
function TurnErrorWithRetry({
  code,
  message,
  detail,
  base,
  wsId,
  agentId,
  agentName,
  turnId,
  convId,
  state,
}: {
  code: string;
  message?: string;
  /** (C-1076) The technical line, shown under Details. */
  detail?: string;
  base: string;
  wsId: string;
  agentId: string;
  agentName?: string;
  /** The failed turn: its text (from its `turn.queued` event) is re-posted after a 202 (C-615). */
  turnId: string;
  convId: string;
  state: TranscriptState;
}) {
  const ws = useWorkspace(wsId);
  // One key per failed turn (RFE-018): a second click, or a retry after a lost response, never opens a second turn.
  const keyRef = useRef<string | null>(null);
  const [repostErr, setRepostErr] = useState<string | null>(null);
  // (C-615) Only the start-failure codes the retry endpoint accepts get the button (C-585, C-610).
  // (FIX-277) Never for an emergency reader: the button reads the agent's computer and restarts it.
  if (!isRetryableCode(code) || isEmergencyReader(ws.data)) {
    // (P6-MIX-3) The turn reached no model: restarting the computer is the fix. Only once the role is known, so an
    // emergency reader never sees the button.
    const restartable = code === MODEL_CONNECTION_CODE && !!ws.data && !isEmergencyReader(ws.data);
    return (
      <ErrorBlock code={code} message={message} detail={detail} base={base} agentId={agentId} agentName={agentName} canOwn={ws.data?.my_role === "owner"}>
        {restartable ? <RestartComputer agentId={agentId} /> : null}
      </ErrorBlock>
    );
  }
  return (
    <ErrorBlock code={code} message={message} detail={detail} base={base} agentId={agentId} agentName={agentName} canOwn={ws.data?.my_role === "owner"}>
      <RetryStart
        agentId={agentId}
        // (C-615) The failed turn stays failed; the re-posted text opens the next turn.
        onRetried={() => {
          const queued = state.events.find((e) => e.type === "turn.queued" && e.payload.turn_id === turnId);
          const text = typeof queued?.payload.text === "string" ? queued.payload.text : "";
          if (!text.trim()) return;
          keyRef.current ??= newIdempotencyKey();
          setRepostErr(null);
          chatApi.send(convId, text, [], keyRef.current).then(
            () => {
              keyRef.current = null;
            },
            (e: unknown) => {
              if (e instanceof ApiError && e.code === "idempotency_key_reused") keyRef.current = null;
              setRepostErr(e instanceof ApiError ? e.message : "The agent's computer restarted, but your message was not re-sent. Send it again.");
            },
          );
        }}
      />
      {repostErr ? (
        <span role="alert" className="mt-1 block text-xs">
          {repostErr}
        </span>
      ) : null}
    </ErrorBlock>
  );
}

/** One sender group: the meta line (name, time, door chip) once, then that sender's blocks. */
export function MessageGroup({
  row,
  state,
  wsId,
  base,
  convId,
  agent,
}: {
  row: Extract<Row, { kind: "group" }>;
  state: TranscriptState;
  wsId: string;
  base: string;
  convId: string;
  agent?: AgentIdent;
}) {
  const person = row.side === "person";
  const name = person ? row.name : (agent?.name ?? "Agent");
  const meta = (
    <p className={cn("flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-muted", person && "justify-end")}>
      <span className="text-xs font-semibold text-ink">{name}</span>
      <time dateTime={row.ts}>{clockTime(row.ts)}</time>
      {row.door ? <Badge>{row.door}</Badge> : null}
    </p>
  );
  const blocks = row.blocks.map((b, i) => (
    <BlockView
      key={b.kind === "tools" || b.kind === "after_turn" ? b.key : `${b.kind}-${"ev" in b ? b.ev.seq : i}`}
      block={b}
      state={state}
      wsId={wsId}
      base={base}
      convId={convId}
      side={row.side}
      agent={agent}
      author={name}
    />
  ));
  if (person) {
    return (
      <div className="flex flex-col items-end gap-1.5">
        {meta}
        {blocks}
      </div>
    );
  }
  return (
    <div className="flex items-start gap-2">
      <Avatar name={agent?.name ?? "Agent"} url={agent?.avatarUrl} tintKey={agent?.id} size={32} />
      <div className="min-w-0 flex-1 space-y-1.5">
        {meta}
        {blocks}
      </div>
    </div>
  );
}

/** A streaming (not yet durable) answer: the agent bubble without the toolbar. */
export function StreamingBubble({ text, agent }: { text: string; agent?: AgentIdent }) {
  return (
    <div className="flex items-start gap-2">
      <Avatar name={agent?.name ?? "Agent"} url={agent?.avatarUrl} tintKey={agent?.id} size={32} />
      <div className="min-w-0 max-w-bubble rounded-card rounded-tl-tail bg-subtle px-3.5 py-2.5 text-sm text-ink">
        <Markdown source={text} streaming />
      </div>
    </div>
  );
}
