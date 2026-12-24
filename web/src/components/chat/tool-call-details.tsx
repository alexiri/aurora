"use client";

import { useQuery } from "@tanstack/react-query";
import { createContext, useContext, useEffect, useId, useState, type ReactNode } from "react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CodeBlock } from "@/components/ui/code-block";
import { ChevronDownIcon } from "@/components/ui/icons";
import { Markdown } from "@/components/ui/markdown";
import { chatApi, type TurnDetail } from "@/lib/api/conversations";

/** `false` for an emergency reader, whom the server refuses the details: then nothing asks for them. */
export const DetailsReadable = createContext(true);

/**
 * A turn's details list, every page of it: the turn's own rows, or with `parent` what the subagent that call
 * started did. `version` changes when the stream says the details changed.
 */
export function useTurnDetails(convId: string, turnId: string, enabled: boolean, version: string, parent?: string) {
  const readable = useContext(DetailsReadable);
  return useQuery({
    queryKey: ["turn-details", convId, turnId, parent ?? "", version],
    enabled: readable && enabled && Boolean(convId && turnId),
    retry: false,
    // The last list of the same thread stays on screen while a newer one loads: no flicker.
    placeholderData: (previous, query) => (query?.queryKey[3] === (parent ?? "") ? previous : undefined),
    queryFn: async () => {
      const items: TurnDetail[] = [];
      let after = 0;
      for (let guard = 0; guard < 20; guard++) {
        const page = await chatApi.details(convId, turnId, after, parent);
        items.push(...page.items);
        if (page.items.length < 500) {
          return { items, capped: page.capped, removed: page.removed, withheld: page.withheld };
        }
        after = page.next_after;
      }
      return { items, capped: true, removed: false, withheld: false };
    },
  });
}

/** "12 KB left out" when a body was cut. */
export const cutNote = (cut: number | null | undefined) =>
  cut ? `${Math.max(1, Math.round(cut / 1024))} KB left out of the middle.` : undefined;

/** A call's two rows. */
export interface CallPair {
  input?: TurnDetail;
  output?: TurnDetail;
}

/** Pairs a list's `tool_input` and `tool_output` rows by call. */
export function pairCalls(items: TurnDetail[]): Map<string, CallPair> {
  const byCall = new Map<string, CallPair>();
  for (const d of items) {
    if (!d.call_id || (d.part !== "tool_input" && d.part !== "tool_output")) continue;
    const found = byCall.get(d.call_id) ?? {};
    found[d.part === "tool_input" ? "input" : "output"] = d;
    byCall.set(d.call_id, found);
  }
  return byCall;
}

/** One stored body, loaded when it is first shown. */
function Body({ convId, detail, label, render }: { convId: string; detail: TurnDetail; label: string; render?: (body: string) => ReactNode }) {
  const body = useQuery({
    queryKey: ["turn-detail", detail.id],
    queryFn: () => chatApi.detail(convId, detail.turn_id, detail.id),
    staleTime: Infinity,
    retry: false,
  });
  if (body.isPending) return <p className="text-xs text-muted">Loading {label.toLowerCase()}…</p>;
  if (body.isError) return <p className="text-xs text-danger-ink">{label} could not be loaded.</p>;
  if (render) return <>{render(body.data.body)}</>;
  return <CodeBlock label={label} text={body.data.body} note={cutNote(detail.cut)} />;
}

function InputOutput({ convId, input, output }: { convId: string } & CallPair) {
  return (
    <>
      {input ? <Body convId={convId} detail={input} label="Input" /> : null}
      {output ? <Body convId={convId} detail={output} label="Output" /> : <p className="text-xs text-muted">No output yet.</p>}
    </>
  );
}

/**
 * The turn's own thinking rows by the step that followed them: `before` a call id, and `after` every call.
 * The list is in the order things happened.
 */
export function placeThinking(items: TurnDetail[]) {
  const before = new Map<string, TurnDetail[]>();
  let after: TurnDetail[] = [];
  for (const d of items) {
    if (d.part === "thinking") after.push(d);
    else if (d.part === "tool_input" && d.call_id) {
      if (after.length) before.set(d.call_id, after);
      after = [];
    }
  }
  return { before, after };
}

/**
 * The thinking between two steps, folded into one row however many blocks it came in. A block is a stored one, or
 * the text that has streamed so far.
 */
export function ThinkingRow({ convId, blocks }: { convId: string; blocks: (TurnDetail | string)[] }) {
  const [open, setOpen] = useState(false);
  const shown = (body: string, cut?: number | null) => (
    <>
      <Markdown source={body} images={false} />
      {cut ? <p className="text-muted">{cutNote(cut)}</p> : null}
    </>
  );
  return (
    <details open={open} onToggle={(e) => setOpen((e.currentTarget as HTMLDetailsElement).open)} className="group/thinking min-w-0">
      <summary className="flex min-h-11 cursor-pointer list-none items-center gap-1.5 text-xs font-medium text-muted hover:text-ink md:min-h-8 [&::-webkit-details-marker]:hidden">
        Thinking
        <ChevronDownIcon aria-hidden="true" className="shrink-0 group-open/thinking:rotate-180" />
      </summary>
      {open ? (
        <div className="mt-1 min-w-0 space-y-2 break-words border-l-2 border-line pl-3 text-xs text-ink-2">
          {/* Keyed by position: a stored block takes the streamed one's place. */}
          {blocks.map((b, i) => (
            <div key={i} className="min-w-0">
              {typeof b === "string" ? shown(b) : <Body convId={convId} detail={b} label="Thinking" render={(body) => shown(body, b.cut)} />}
            </div>
          ))}
        </div>
      ) : null}
    </details>
  );
}

/** A thread's rows with each run of thinking as one entry. An output shows with its call, so it ends no run. */
function threadRows(items: TurnDetail[]): (TurnDetail | TurnDetail[])[] {
  const rows: (TurnDetail | TurnDetail[])[] = [];
  for (const d of items) {
    if (d.part === "tool_output") continue;
    const last = rows.at(-1);
    if (d.part !== "thinking") rows.push(d);
    else if (Array.isArray(last)) last.push(d);
    else rows.push([d]);
  }
  return rows;
}

const collapsed = (s: string) => s.replace(/\s+/g, " ").trim();

/** The streamed blocks that no stored row shows yet (each row covers one block). */
export function uncovered(live: { text: string }[], stored: TurnDetail[]): string[] {
  const rows = stored.filter((d) => d.part === "thinking").map((d) => collapsed(d.preview));
  return live
    .map((b) => b.text)
    .filter((text) => {
      const said = collapsed(text);
      const at = rows.findIndex((row) => row !== "" && (said.includes(row.slice(0, 40)) || (said.length >= 20 && row.includes(said.slice(0, 40)))));
      if (at < 0) return true;
      rows.splice(at, 1);
      return false;
    });
}

/** `true` once the element has been on screen, so a long chat asks only for the turns that are read. */
function useSeen() {
  const [seen, setSeen] = useState(typeof IntersectionObserver === "undefined");
  const [node, setNode] = useState<HTMLElement | null>(null);
  useEffect(() => {
    if (seen || !node) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) setSeen(true);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [seen, node]);
  return { seen, ref: setNode };
}

/**
 * The thinking after the turn's last step: above its answer once it ended, and while it runs the blocks still
 * streaming too. Nothing at all when there is none, or for a reader who may not read details.
 */
export function TurnThinking({
  convId,
  turnId,
  version = 0,
  live = [],
}: {
  convId: string;
  turnId: string;
  version?: number;
  live?: { text: string }[];
}) {
  const { seen, ref } = useSeen();
  const list = useTurnDetails(convId, turnId, seen, `${version}`);
  const items = list.data?.items ?? [];
  const blocks = [...placeThinking(items).after, ...uncovered(live, items)];
  const any = blocks.length > 0;
  return (
    <div ref={ref} className={any ? "min-w-0 max-w-chat-card" : "!m-0 h-0"}>
      {any ? <ThinkingRow convId={convId} blocks={blocks} /> : null}
    </div>
  );
}

/** A call's input and output, as stored, and what its subagent did when it started one. */
export function CallDetails({ convId, input, output, version }: { convId: string; version: string } & CallPair) {
  return (
    <div className="w-full min-w-0 space-y-2">
      <InputOutput convId={convId} input={input} output={output} />
      {input?.call_id && input.children > 0 ? (
        <SubagentThread convId={convId} turnId={input.turn_id} callId={input.call_id} version={version} />
      ) : null}
    </div>
  );
}

/**
 * What a subagent did: its task, what it wrote and its calls, in order. It is indented once; a subagent of this
 * one replaces the thread, with "Back", so a narrow screen never indents twice.
 */
function SubagentThread({ convId, turnId, callId, version }: { convId: string; turnId: string; callId: string; version: string }) {
  const [deeper, setDeeper] = useState<string[]>([]);
  const parent = deeper.at(-1) ?? callId;
  const list = useTurnDetails(convId, turnId, true, version, parent);
  const calls = pairCalls(list.data?.items ?? []);
  return (
    <section aria-label="Subagent" className="min-w-0 space-y-2 border-l-2 border-line pl-3">
      <div className="flex min-w-0 items-center justify-between gap-2">
        <h4 className="text-xs font-semibold text-ink-2">{deeper.length ? "Subagent of a subagent" : "Subagent"}</h4>
        {deeper.length ? (
          <Button variant="ghost" size="sm" onClick={() => setDeeper((d) => d.slice(0, -1))}>
            Back
          </Button>
        ) : null}
      </div>
      {list.isPending ? <p className="text-xs text-muted">Loading the subagent…</p> : null}
      {list.isError ? <p className="text-xs text-danger-ink">The subagent could not be loaded.</p> : null}
      {threadRows(list.data?.items ?? []).map((d) => {
        if (Array.isArray(d)) return <ThinkingRow key={d[0].id} convId={convId} blocks={d} />;
        if (d.part === "prompt") return <Body key={d.id} convId={convId} detail={d} label="Task" />;
        if (d.part === "text")
          return (
            <Body
              key={d.id}
              convId={convId}
              detail={d}
              label="Message"
              render={(text) => (
                <div className="min-w-0 break-words text-xs text-ink-2">
                  <Markdown source={text} images={false} />
                  {d.cut ? <p className="text-muted">{cutNote(d.cut)}</p> : null}
                </div>
              )}
            />
          );
        if (d.part !== "tool_input" || !d.call_id) return null;
        const id = d.call_id;
        return (
          <ThreadCall
            key={d.id}
            convId={convId}
            input={d}
            output={calls.get(id)?.output}
            onOpen={d.children > 0 ? () => setDeeper((p) => [...p, id]) : undefined}
          />
        );
      })}
    </section>
  );
}

function ThreadCall({ convId, input, output, onOpen }: { convId: string; input: TurnDetail; output?: TurnDetail; onOpen?: () => void }) {
  const [shown, setShown] = useState(false);
  const panel = useId();
  const what = input.preview.split("\n", 1)[0];
  return (
    <div className="min-w-0 space-y-2">
      <div className="flex min-w-0 items-center gap-2">
        {output?.ok === false ? <Badge tone="danger">Failed</Badge> : null}
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-ink-2">
          <span className="font-medium text-ink">{input.name}</span> {what}
        </span>
        {output ? null : <span className="shrink-0 text-xs text-muted">running…</span>}
        <DisclosureButton shown={shown} controls={panel} what={what || input.name || "call"} onToggle={() => setShown((v) => !v)} />
      </div>
      {shown ? (
        <div id={panel} className="min-w-0 space-y-2">
          <InputOutput convId={convId} input={input} output={output} />
        </div>
      ) : null}
      {onOpen ? (
        <Button variant="ghost" size="sm" onClick={onOpen}>
          Open its subagent
        </Button>
      ) : null}
    </div>
  );
}

/** Opens a call's input and output. */
export function DisclosureButton({ shown, controls, what, onToggle }: { shown: boolean; controls: string; what: string; onToggle: () => void }) {
  return (
    <button
      type="button"
      aria-expanded={shown}
      aria-controls={controls}
      aria-label={`${shown ? "Hide" : "Show"} input and output: ${what}`}
      onClick={onToggle}
      className="-my-1 inline-flex size-11 shrink-0 items-center justify-center rounded-control text-ink-2 hover:bg-subtle hover:text-ink md:size-8"
    >
      <ChevronDownIcon aria-hidden="true" className={shown ? "rotate-180" : ""} />
    </button>
  );
}
