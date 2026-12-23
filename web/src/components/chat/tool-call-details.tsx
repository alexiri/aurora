"use client";

import { useQuery } from "@tanstack/react-query";
import { useId, useState, type ReactNode } from "react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CodeBlock } from "@/components/ui/code-block";
import { ChevronDownIcon } from "@/components/ui/icons";
import { Markdown } from "@/components/ui/markdown";
import { chatApi, type TurnDetail } from "@/lib/api/conversations";

/**
 * A turn's details list, every page of it: the turn's own rows, or with `parent` what the subagent that call
 * started did. `version` changes when the stream says the details changed.
 */
export function useTurnDetails(convId: string, turnId: string, enabled: boolean, version: string, parent?: string) {
  return useQuery({
    queryKey: ["turn-details", convId, turnId, parent ?? "", version],
    enabled: enabled && Boolean(convId && turnId),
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
      {(list.data?.items ?? []).map((d) => {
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
