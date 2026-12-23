"use client";

import { useState } from "react";

import { copyLabel, useCopy } from "@/lib/use-copy";

import { Button } from "./button";
import { CheckIcon, CopyIcon } from "./icons";
import { TextViewer } from "./text-viewer";

/** Longer text starts folded to this many lines, with "Show all". */
export const CODE_LINES = 20;

/**
 * (P6-DETAILS) Plain text in a labelled block with a Copy button: the first 20 lines, then "Show all". Text is a
 * React child, never markup: no Markdown, links, HTML or ANSI. Lines scroll inside the block, so the page never
 * scrolls sideways.
 */
export function CodeBlock({ label, text, note }: { label: string; text: string; note?: string }) {
  const { state, copy } = useCopy();
  const [all, setAll] = useState(false);
  const lines = text.split("\n");
  const long = lines.length > CODE_LINES + 1;
  const shown = long && !all ? lines.slice(0, CODE_LINES).join("\n") : text;
  return (
    <div className="min-w-0 space-y-1">
      <div className="flex min-w-0 items-center justify-between gap-2">
        <span className="text-xs font-semibold text-ink-2">{label}</span>
        <Button variant="ghost" size="sm" aria-label={`Copy ${label.toLowerCase()}`} onClick={() => copy(text)}>
          {state === "copied" ? <CheckIcon aria-hidden="true" /> : <CopyIcon aria-hidden="true" />}
          {copyLabel(state)}
        </Button>
      </div>
      <TextViewer label={label} text={shown} />
      {long ? (
        <Button variant="ghost" size="sm" aria-expanded={all} onClick={() => setAll((v) => !v)}>
          {all ? "Show less" : `Show all ${lines.length} lines`}
        </Button>
      ) : null}
      {note ? <p className="text-xs text-muted">{note}</p> : null}
    </div>
  );
}
