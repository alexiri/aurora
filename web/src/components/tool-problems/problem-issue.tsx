"use client";

import { useRouter } from "next/navigation";
import { useId, useState } from "react";

import { ErrorState, Loading } from "@/components/states";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CopyIcon, MoreIcon } from "@/components/ui/icons";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { ErrorNotice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { useDeleteProblem, useMergeProblems, useProblem, type ProblemScope } from "@/lib/api/tool-problems";
import { formatDay } from "@/lib/format-date";

import { ProblemBadges } from "./badges";
import { DeleteDialog, IgnoreDialog, MergeDialog, ResolveDialog, type TriageChoice } from "./dialogs";
import { EditDialog } from "./issue-actions";
import { Reports } from "./issue-reports";
import { Affected, Breakdowns, Graph, History, Numbers, Signals } from "./issue-sections";
import { useCopyFeedback } from "./use-copy-feedback";
import { useTriage } from "./use-triage";
import { WhoDecides } from "./who-decides";
import { ignoreWords, issueHref, listHref, resolveWords, statusWords } from "./words";

type Open = "resolve" | "ignore" | "edit" | "merge" | "delete" | null;

/** One problem (`14 §Tool problems` › The issue page), on either dashboard. */
export function ProblemIssue({ scope, id }: { scope: ProblemScope; id: string }) {
  const router = useRouter();
  const q = useProblem(scope, id);
  const triage = useTriage();
  const feedback = useCopyFeedback(scope);
  const merge = useMergeProblems(scope);
  const remove = useDeleteProblem(scope, id);
  const [open, setOpen] = useState<Open>(null);
  const [splitting, setSplitting] = useState(false);
  const menu = useId().replace(/:/g, "");

  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  const issue = q.data;
  const instance = scope.kind === "instance";
  // The server says what this viewer may do; an organization's page never offers triage or the instance's actions.
  const can = {
    triage: instance && issue.can.triage,
    export: issue.can.export,
    edit: instance && issue.can.edit,
    merge: instance && issue.can.merge,
    split: instance && issue.can.split,
    delete: instance && issue.can.delete,
  };
  const close = () => {
    setOpen(null);
    merge.reset();
    remove.reset();
  };
  const act = (choice: TriageChoice) => {
    close();
    void triage.run({ body: { ids: [issue.id], ...choice }, names: new Map([[issue.id, issue.ref]]) });
  };
  const detail =
    issue.status === "resolved" ? resolveWords(issue.resolved) : issue.status === "ignored" ? ignoreWords(issue.ignore, formatDay) : null;

  return (
    <div className="space-y-6">
      <div className="space-y-3">
        <PageHeader
          className="mb-0"
          breadcrumb={[{ label: "Tool problems", href: listHref(scope) }, { label: issue.ref }]}
          title={<span className="[overflow-wrap:anywhere]">{issue.title}</span>}
          actions={
            <>
              {can.export ? (
                <Button type="button" disabled={feedback.busy !== null} onClick={() => feedback.copy(issue.id)}>
                  <CopyIcon aria-hidden="true" className="size-4" />
                  Copy feedback
                </Button>
              ) : null}
              {can.triage && issue.status === "unresolved" ? (
                <>
                  <Button type="button" variant="outline" disabled={triage.busy} onClick={() => setOpen("resolve")}>
                    Resolve
                  </Button>
                  <Button type="button" variant="outline" disabled={triage.busy} onClick={() => setOpen("ignore")}>
                    Ignore
                  </Button>
                </>
              ) : null}
              {can.triage && issue.status !== "unresolved" ? (
                <Button type="button" variant="outline" disabled={triage.busy} onClick={() => act({ action: "unresolve" })}>
                  Unresolve
                </Button>
              ) : null}
              {instance ? (
                <Menu>
                  <MenuTrigger asChild>
                    <Button id={menu} type="button" variant="outline" aria-label="More actions">
                      <MoreIcon aria-hidden="true" className="size-4" />
                    </Button>
                  </MenuTrigger>
                  <MenuContent align="end">
                    {can.triage ? <MenuItem onSelect={() => act({ action: "review" })}>Mark reviewed</MenuItem> : null}
                    {can.edit ? <MenuItem onSelect={() => setOpen("edit")}>Edit title and description</MenuItem> : null}
                    {can.merge ? <MenuItem onSelect={() => setOpen("merge")}>Merge into…</MenuItem> : null}
                    {can.split ? <MenuItem onSelect={() => setSplitting(true)}>Split…</MenuItem> : null}
                    {can.delete ? (
                      <MenuItem className="text-danger-ink" onSelect={() => setOpen("delete")}>
                        Delete…
                      </MenuItem>
                    ) : null}
                  </MenuContent>
                </Menu>
              ) : null}
            </>
          }
        />
        <div data-testid="issue-meta" className="flex flex-wrap items-center gap-2 text-sm text-ink-2">
          <span className="font-mono text-xs">{issue.ref}</span>
          <ProblemBadges badges={issue.badges} actionId={instance ? menu : undefined} />
          <Badge tone="neutral">{statusWords(issue.status)}</Badge>
          {detail && detail !== statusWords(issue.status) ? <span>{detail}</span> : null}
          {issue.merged_from.length > 0 ? <span>Includes {issue.merged_from.join(", ")}</span> : null}
        </div>
        {instance ? null : <WhoDecides />}
        {issue.description ? <p className="max-w-prose whitespace-pre-wrap text-sm text-ink [overflow-wrap:anywhere]">{issue.description}</p> : null}
      </div>
      {triage.ui}
      {feedback.ui}
      <Numbers scope={scope} issue={issue} />
      <Graph daily={issue.daily} />
      <Breakdowns issue={issue} />
      <Affected issue={issue} />
      <Signals issue={issue} />
      <Reports
        scope={scope}
        id={issue.id}
        canSplit={can.split}
        splitting={splitting}
        onSplitting={setSplitting}
        onSplit={(created) => router.push(issueHref(scope, created))}
      />
      <History entries={issue.history} more={issue.history_more} />

      {open === "resolve" ? <ResolveDialog issue={issue} onClose={close} onSubmit={act} /> : null}
      {open === "ignore" ? <IgnoreDialog issueRef={issue.ref} onClose={close} onSubmit={act} /> : null}
      {open === "edit" ? <EditDialog scope={scope} issue={issue} onClose={close} /> : null}
      {open === "merge" ? (
        <MergeDialog
          scope={scope}
          sources={[issue]}
          amongSources={false}
          busy={merge.isPending}
          error={merge.error}
          onClose={close}
          onMerge={(ids, into) =>
            merge.mutate(
              { ids, into },
              {
                onSuccess: () => {
                  close();
                  router.push(issueHref(scope, into));
                },
              },
            )
          }
        />
      ) : null}
      {open === "delete" ? (
        <DeleteDialog
          count={1}
          busy={remove.isPending}
          error={<ErrorNotice error={remove.error} />}
          onClose={close}
          onDelete={() =>
            remove.mutate(undefined, {
              onSuccess: () => {
                close();
                router.push(listHref(scope));
              },
            })
          }
          onIgnoreInstead={() => setOpen("ignore")}
        />
      ) : null}
    </div>
  );
}
