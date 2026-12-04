"use client";

import { useId, useState } from "react";

import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

/**
 * (P6-CARD-4, D-551, docs/14 §Text a request proposes) A text someone else wrote that a person has to read before
 * deciding: shown whole, with its line breaks and indentation, as a bounded box that scrolls by itself (long lines
 * scroll inside it, never the page), with **Show all N lines** when it is taller than the box. `compact` is for several
 * boxes in one card. The text is a React child, never markup (SEC-117); what cannot be seen in it was written out by
 * the server, which says so in `note`.
 */
export function QuotedBlock({ label, heading, text, lines, note, compact = false }: { label: string; heading?: string | null; text: string; lines: number; note?: string | null; compact?: boolean }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  // The lines the closed box holds: fewer on a phone.
  const [phone, wide] = compact ? [3, 4] : [8, 12];
  const name = heading ? `${label}: ${heading}` : label;
  return (
    <div className="min-w-0 space-y-1" data-testid="quoted-block">
      {heading ? <p className="font-mono text-xs font-semibold text-ink [overflow-wrap:anywhere]">{heading}</p> : null}
      <pre
        id={id}
        // A labelled group, not a landmark: several cards of one page may each quote a "Message".
        role="group"
        aria-label={name}
        tabIndex={0}
        className={cn(
          "min-w-0 max-w-full overflow-auto whitespace-pre rounded-control border border-line bg-surface px-3 py-2 font-mono text-xs leading-5 text-ink",
          // Closed: 3 or 8 lines on a phone, 4 or 12 from `sm` (a line is 1.25 rem). Opened: 60 % of the window.
          open ? "max-h-[60vh]" : compact ? "max-h-20 sm:max-h-24" : "max-h-44 sm:max-h-64",
        )}
      >
        {text}
      </pre>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        {lines > phone ? (
          <Button type="button" variant="ghost" size="sm" className={cn("min-h-11 px-2 sm:min-h-8", lines <= wide && "sm:hidden")} aria-expanded={open} aria-controls={id} onClick={() => setOpen((o) => !o)}>
            {open ? "Show fewer lines" : `Show all ${lines} lines`}
          </Button>
        ) : null}
        {note ? <p className="text-xs text-muted">{note}</p> : null}
      </div>
    </div>
  );
}
