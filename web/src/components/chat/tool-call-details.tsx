"use client";

import { useQuery } from "@tanstack/react-query";

import { CodeBlock } from "@/components/ui/code-block";
import { chatApi, type TurnDetail } from "@/lib/api/conversations";

/** A turn's details list: every page of it. `version` changes when the stream says they changed. */
export function useTurnDetails(convId: string, turnId: string, enabled: boolean, version: string) {
  return useQuery({
    queryKey: ["turn-details", convId, turnId, version],
    enabled: enabled && Boolean(convId && turnId),
    retry: false,
    // The last list stays on screen while a newer one loads: no flicker.
    placeholderData: (previous) => previous,
    queryFn: async () => {
      const items: TurnDetail[] = [];
      let after = 0;
      for (let guard = 0; guard < 20; guard++) {
        const page = await chatApi.details(convId, turnId, after);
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

/** One stored body, loaded when its call is opened. */
function Body({ convId, detail, label }: { convId: string; detail: TurnDetail; label: string }) {
  const body = useQuery({
    queryKey: ["turn-detail", detail.id],
    queryFn: () => chatApi.detail(convId, detail.turn_id, detail.id),
    staleTime: Infinity,
    retry: false,
  });
  if (body.isPending) return <p className="text-xs text-muted">Loading {label.toLowerCase()}…</p>;
  if (body.isError) return <p className="text-xs text-danger-ink">{label} could not be loaded.</p>;
  return <CodeBlock label={label} text={body.data.body} note={cutNote(detail.cut)} />;
}

/** A call's input and output, as stored. */
export function CallDetails({ convId, input, output }: { convId: string; input?: TurnDetail; output?: TurnDetail }) {
  return (
    <div className="w-full min-w-0 space-y-2">
      {input ? <Body convId={convId} detail={input} label="Input" /> : null}
      {output ? <Body convId={convId} detail={output} label="Output" /> : <p className="text-xs text-muted">No output yet.</p>}
    </div>
  );
}
