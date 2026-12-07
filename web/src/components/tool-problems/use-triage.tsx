"use client";

import { useCallback, useState, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { showUndoToast } from "@/components/ui/undo-toast";
import { ApiError } from "@/lib/api/client";
import { triageProblems, undoAction, useRefreshProblems, type TriageRequest } from "@/lib/api/tool-problems";

import { failureLines, problems } from "./words";

const INSTANCE = { kind: "instance" } as const;

export const UNDO_TOO_LATE = "Too late to undo: change it back by hand.";

const DONE: Record<string, string> = { resolve: "Resolved", ignore: "Ignored", unresolve: "Reopened", review: "Marked" };

/** "Resolved TP-4", "Ignored 3 problems", "Marked 3 problems as reviewed". */
function doneSentence(action: string, ids: readonly string[], names: ReadonlyMap<string, string>): string {
  const what = ids.length === 1 && names.has(ids[0]!) ? names.get(ids[0]!)! : problems(ids.length);
  return `${DONE[action] ?? "Changed"} ${what}${action === "review" ? " as reviewed" : ""}`;
}

export interface TriageInput {
  body: TriageRequest;
  /** Each issue's ref, for the sentences. */
  names: ReadonlyMap<string, string>;
}

/**
 * (C-1200, C-1274) One triage action of an instance admin on one issue or many: the request, the toast with **Undo**, and in words the issues the
 * action or its Undo left alone. Render `ui` once above the list or the issue.
 */
export function useTriage(): { run: (input: TriageInput) => Promise<boolean>; busy: boolean; ui: ReactNode } {
  const refresh = useRefreshProblems(INSTANCE);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [lines, setLines] = useState<string[]>([]);
  const [tooLate, setTooLate] = useState(false);

  const reset = () => {
    setError(null);
    setLines([]);
    setTooLate(false);
  };

  const undo = useCallback(
    async (actionId: string, names: ReadonlyMap<string, string>) => {
      reset();
      try {
        const out = await undoAction(actionId);
        setLines(failureLines(out.results, names));
      } catch (e) {
        if (e instanceof ApiError && e.code === "undo_expired") setTooLate(true);
        else setError(e);
      }
      await refresh();
    },
    [refresh],
  );

  const run = useCallback(
    async ({ body, names }: TriageInput) => {
      reset();
      setBusy(true);
      try {
        const out = await triageProblems(body);
        setLines(failureLines(out.results, names));
        const changed = out.results.filter((r) => r.ok).map((r) => r.id);
        if (changed.length > 0) {
          showUndoToast(doneSentence(body.action, changed, names), () => void undo(out.action_id, names));
        }
        await refresh();
        return true;
      } catch (e) {
        setError(e);
        return false;
      } finally {
        setBusy(false);
      }
    },
    [refresh, undo],
  );

  const ui = (
    <>
      <ErrorNotice error={error} />
      {tooLate ? (
        <Notice tone="danger" role="alert">
          {UNDO_TOO_LATE}
        </Notice>
      ) : null}
      {lines.length > 0 ? (
        <Notice tone="neutral" role="status" data-testid="action-failures" className="space-y-2">
          <ul className="list-disc pl-5">
            {lines.map((l) => (
              <li key={l}>{l}</li>
            ))}
          </ul>
          <Button type="button" size="sm" variant="ghost" onClick={() => setLines([])}>
            Dismiss
          </Button>
        </Notice>
      ) : null}
    </>
  );
  return { run, busy, ui };
}
