"use client";

import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useState } from "react";

import { Button, buttonVariants } from "@/components/ui/button";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { Section } from "@/components/ui/section";
import { TypeToConfirm } from "@/components/ui/type-to-confirm";
import { chatApi, useDeleteFiles, useKeepFiles, useWithdrawDeleteFiles } from "@/lib/api/conversations";
import type { SandboxFiles } from "@/lib/api/conversations";
import { sizeWords } from "@/lib/computer-size";
import { formatAge } from "@/lib/format-date";

/** "5 December 2026": the date in words, from an ISO timestamp. */
function dateWords(iso: string): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "" : d.toLocaleDateString(undefined, { day: "numeric", month: "long", year: "numeric" });
}

/** "1 day", "30 days". */
function daysWords(n: number): string {
  return `${n} ${n === 1 ? "day" : "days"}`;
}

/**
 * (FIX-375, D-596, C-1278 (2)) The **Files** fact line, for everyone who sees the Computer tab: when the computer was last
 * used and, if it is not used again, when its files go. The dates come from the API's one clock; nothing is computed here.
 * The week warning with Keep files (above) is not repeated.
 */
export function ComputerFilesFacts({ files, running }: { files: SandboxFiles | undefined; running: boolean }) {
  if (!files || files.has_files === undefined) return null;
  const last = files.last_used_at ? `Last used ${dateWords(files.last_used_at)} (${formatAge(files.last_used_at)}).` : "";
  let text: string;
  if (running) {
    text = "In use now.";
  } else if (!files.has_files) {
    text = files.removed_at ? `Its files were removed on ${dateWords(files.removed_at)}.` : "Nothing saved yet: its computer hasn't run.";
  } else if (files.retention_days === 0) {
    text = `${last} Files are kept until someone deletes them.`.trim();
  } else if (!files.removal_at) {
    text = last;
  } else {
    text = `${last} If it isn't used again, its files will be removed on ${dateWords(files.removal_at)}.`.trim();
  }
  // (FIX-376) The size, where there are files; its age on hover and after it. Display only.
  const size =
    files.has_files || running ? (
      <>
        {" "}
        <span data-testid="computer-files-size" title={files.used_measured_at ? `Measured ${dateWords(files.used_measured_at)}` : undefined}>
          {sizeWords(files.used_bytes, files.capacity_bytes, files.used_complete)}
          {files.used_measured_at ? ` (measured ${formatAge(files.used_measured_at)})` : ""}.
        </span>
      </>
    ) : null;
  return (
    <p className="text-sm text-ink-2" data-testid="computer-files-facts">
      <span className="font-medium text-ink">Files</span> · {text}
      {size}
    </p>
  );
}

/**
 * (P6-LIM-8, D-593, C-1277) What the Computer's state line says about the computer's files: the warning with **Keep
 * files** while they are due for removal, "Removing its files…" while a removal is ordered, and after a removal what
 * happened, until the next start. Nothing when there is nothing to say.
 */
export function ComputerFilesNotice({ agentId, files }: { agentId: string; files: SandboxFiles | undefined }) {
  const keep = useKeepFiles(agentId);
  if (!files) return null;
  if (files.removal_pending) {
    return (
      <Notice role="status" data-testid="computer-files-notice">
        {files.removal_reason === "requested"
          ? "Removing its files…"
          : "Removing its files… It continues when its computer's runner is back, if it is away."}
      </Notice>
    );
  }
  if (files.removal_due_at) {
    return (
      <div className="space-y-2">
        <Notice tone="pending" role="status" className="flex flex-wrap items-center justify-between gap-2" data-testid="computer-files-notice">
          <span>
            Its files will be removed on {dateWords(files.removal_due_at)} because the computer hasn&apos;t been used for{" "}
            {daysWords(files.retention_days)}.
          </span>
          <Button size="sm" variant="outline" disabled={keep.isPending} onClick={() => keep.mutate(undefined)} data-testid="computer-files-keep">
            Keep files
          </Button>
        </Notice>
        <ErrorNotice error={keep.error} />
      </div>
    );
  }
  if (files.removed_at) {
    const why =
      files.removed_reason === "requested"
        ? files.removed_by
          ? `by ${files.removed_by}`
          : "at a person's request"
        : files.removed_idle_days
          ? `not used for ${daysWords(files.removed_idle_days)}`
          : "not used for a long time";
    return (
      <Notice role="status" data-testid="computer-files-removed">
        Its files were removed on {dateWords(files.removed_at)} ({why}). The next start begins with an empty computer.
      </Notice>
    );
  }
  return null;
}

/**
 * (P6-LIM-8, C-1277, SEC-206) **Delete files now**, in the administrators' area of Details: a destructive button that opens
 * the type-the-handle dialog. Disabled for a frozen agent (its files are kept for investigation). A refused removal
 * (`removal_failed`) shows here to administrators only (the API sends it to nobody else).
 */
export function DeleteFilesSection({
  agentId,
  agentName,
  handle,
  frozen,
  files,
}: {
  agentId: string;
  agentName: string;
  handle: string;
  frozen: boolean;
  files: SandboxFiles | undefined;
}) {
  const del = useDeleteFiles(agentId);
  const withdraw = useWithdrawDeleteFiles(agentId);
  const [open, setOpen] = useState(false);
  const busy = files?.removal_pending === true;
  return (
    <Section id="computer-files" title="Files" description={`What ${agentName} saved on its computer: repositories, installed tools and other files.`} card>
      <div className="flex flex-wrap items-center gap-3">
        <Button variant="danger" size="sm" disabled={frozen || busy} onClick={() => setOpen(true)} data-testid="computer-files-delete">
          Delete files now
        </Button>
        {frozen ? <span className="text-sm text-muted">A paused agent&apos;s files are kept for investigation.</span> : null}
        {busy ? <span className="text-sm text-muted">Removing its files…</span> : null}
        {busy && files?.removal_reason === "requested" ? (
          <Button variant="outline" size="sm" disabled={withdraw.isPending} onClick={() => withdraw.mutate(undefined)} data-testid="computer-files-withdraw">
            Cancel deletion
          </Button>
        ) : null}
      </div>
      <ErrorNotice error={withdraw.error} />
      {files?.removal_failed ? (
        <Notice tone="danger" role="alert" className="mt-3" data-testid="computer-files-failed">
          Its files could not be removed ({files.removal_failed}).
        </Notice>
      ) : null}
      <TypeToConfirm
        open={open}
        onOpenChange={setOpen}
        title={`Delete ${agentName}'s files?`}
        consequence={`Delete ${agentName}'s files? Repositories, installed tools and anything else saved on its computer are removed. Its memories, skills, instructions and conversations stay. This can't be undone.`}
        noun="agent"
        typeLabel="Type the agent's handle to confirm"
        name={handle}
        confirmLabel="Delete files"
        run={(typed) => del.mutateAsync(typed.trim())}
        onDone={() => undefined}
      />
    </Section>
  );
}

/**
 * (P6-LIM-8, C-1277) The action of the attention item `computer_files_expiring` (its `subject_id` is the agent): **Keep
 * files** right in the feed, no page change; the feed refreshes and the item goes.
 */
export function KeepFilesAction({ agentId, title }: { agentId: string; title: string }) {
  const keep = useKeepFiles(agentId);
  return (
    <Button variant="outline" size="sm" disabled={keep.isPending} aria-label={`Keep files: ${title}`} onClick={() => keep.mutate(undefined)} data-testid="computer-files-keep">
      Keep files
    </Button>
  );
}

/**
 * (P6-LIM-8, C-1277) The action of a `computer_files_expiring` item: **Keep files** for someone who can use the agent
 * (Keep is `can_use`: for an organization or instance administrator who only administers it, it answers 404), else a link to
 * the agent's Computer page. Whether the caller can use the agent is read from the agent's computer, which answers them or
 * not; until it answers, the link shows.
 */
export function FilesItemAction({ item }: { item: { subject_id: string; title: string; action?: { label: string; href: string } | null } }) {
  const q = useQuery({
    queryKey: ["agents", item.subject_id, "sandbox"] as const,
    queryFn: () => chatApi.sandbox(item.subject_id),
    retry: false,
    staleTime: 60_000,
  });
  if (q.isSuccess) return <KeepFilesAction agentId={item.subject_id} title={item.title} />;
  if (!item.action) return null;
  return (
    <Link href={item.action.href} aria-label={`Open computer: ${item.title}`} className={buttonVariants({ variant: "outline", size: "sm" })}>
      Open computer
    </Link>
  );
}
