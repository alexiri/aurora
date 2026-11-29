"use client";

import { useCallback, useRef, useState, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogClose, DialogContent } from "@/components/ui/dialog";
import { inputClass } from "@/components/ui/field";
import { ErrorNotice } from "@/components/ui/notice";
import { showUndoToast } from "@/components/ui/undo-toast";
import { fetchExport, type ExportText, type ProblemScope } from "@/lib/api/tool-problems";
import { useCopy } from "@/lib/use-copy";
import { cn } from "@/lib/utils";

import { plural, SHARE_NOTICE } from "./words";

/** "Copied the problem with 12 reports (40 left out). It holds reports written by agents: …" */
export function copiedSentence({ included, omitted }: Pick<ExportText, "included" | "omitted">): string {
  const left = omitted > 0 ? ` (${omitted.toLocaleString("en-US")} left out)` : "";
  return `Copied the problem with ${plural(included, "report")}${left}. ${SHARE_NOTICE}`;
}

/** Whether the browser took the text: it refuses without permission, on an insecure origin, or by throwing. */
async function writeClipboard(text: string): Promise<boolean> {
  try {
    if (!navigator.clipboard) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/**
 * (C-1203, D-525) The one **Copy feedback**: it fetches the server's text and puts it on the clipboard exactly as
 * received. When the browser refuses, a dialog shows it in a read-only, selected text area. Render `ui` once on the page:
 * it holds that dialog and the export's own failure.
 */
export function useCopyFeedback(scope: ProblemScope): { copy: (id: string) => void; busy: string | null; ui: ReactNode } {
  const [busy, setBusy] = useState<string | null>(null);
  const [fallback, setFallback] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);
  const running = useRef(false);

  const copy = useCallback(
    (id: string) => {
      if (running.current) return;
      running.current = true;
      setBusy(id);
      setError(null);
      void (async () => {
        try {
          const out = await fetchExport(scope, id);
          if (await writeClipboard(out.text)) showUndoToast(copiedSentence(out), undefined, { success: true });
          else setFallback(out.text);
        } catch (e) {
          setError(e);
        } finally {
          running.current = false;
          setBusy(null);
        }
      })();
    },
    [scope],
  );

  const ui = (
    <>
      <ErrorNotice error={error} />
      {fallback !== null ? <CopyDialog text={fallback} onClose={() => setFallback(null)} /> : null}
    </>
  );
  return { copy, busy, ui };
}

function CopyDialog({ text, onClose }: { text: string; onClose: () => void }) {
  const area = useRef<HTMLTextAreaElement>(null);
  const { state, copy } = useCopy();
  const select = () => {
    area.current?.focus();
    area.current?.select();
  };
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent
        title="Copy the feedback"
        description={`Your browser didn't let Aurora copy. ${SHARE_NOTICE}`}
        size="xl"
        onOpenAutoFocus={(e) => {
          e.preventDefault();
          select();
        }}
        footer={
          <div className="flex flex-wrap items-center justify-end gap-2">
            <p role="status" className="mr-auto min-w-0 text-xs text-ink-2">
              {state === "failed" ? "Your browser blocked copying: the text is selected, copy it with your keyboard." : ""}
            </p>
            <DialogClose asChild>
              <Button type="button" variant="outline">
                Close
              </Button>
            </DialogClose>
            <Button
              type="button"
              onClick={() => {
                select();
                copy(text);
              }}
            >
              {state === "copied" ? "Copied" : "Copy"}
            </Button>
          </div>
        }
      >
        <textarea ref={area} readOnly value={text} rows={16} aria-label="Feedback text" className={cn(inputClass, "font-mono text-xs")} />
      </DialogContent>
    </Dialog>
  );
}
