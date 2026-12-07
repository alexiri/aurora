"use client";

import { useState } from "react";

import { EmptyState, ErrorState, Loading } from "@/components/states";
import { BulkBar, useSelection } from "@/components/ui/bulk-bar";
import { Button } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { ErrorNotice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { tabId, tabPanelId, Tabs } from "@/components/ui/tabs";
import { useDeleteProblems, useMergeProblems, useProblemList, type IssueRow, type ProblemScope } from "@/lib/api/tool-problems";

import { DeleteDialog, IgnoreAgentsDialog, IgnoreDialog, MergeDialog, ResolveDialog, type TriageChoice } from "./dialogs";
import { FailedOperations } from "./failed-operations";
import { filtered, queryOf, TABS, useListView, type ListTab } from "./filters";
import { ListToolbar } from "./list-toolbar";
import { ProblemRows } from "./problem-rows";
import { SharingSwitch, ToolProblemSettings } from "./settings";
import { useCopyFeedback } from "./use-copy-feedback";
import { useTriage } from "./use-triage";
import { WhoDecides } from "./who-decides";
import { BULK_MAX, statusWords } from "./words";

const LEAD = "Problems agents reported with their tools, grouped and ranked by how many agents hit them.";
const TAB_BASE = "tool-problems";

const EMPTY: Record<ListTab, string> = {
  unresolved: "No unresolved problems. Agents report problems here when a tool makes them struggle.",
  resolved: "No resolved problems.",
  ignored: "No ignored problems.",
  all: "No problems yet. Agents report problems here when a tool makes them struggle.",
};

type Open =
  | { kind: "resolve"; row: IssueRow }
  | { kind: "ignore"; row: IssueRow }
  | { kind: "agents" }
  | { kind: "merge" }
  | { kind: "delete" }
  | null;

/** The list of one dashboard's problems (`14 §Tool problems` › The list): Administration's or an organization's. */
export function ProblemList({ scope }: { scope: ProblemScope }) {
  const [view, set] = useListView();
  const query = queryOf(view);
  const q = useProblemList(scope, query);
  const rows = q.data?.items ?? [];
  const ids = rows.map((r) => r.id);
  const selection = useSelection(ids);
  // A tick belongs to the view it was made on.
  const viewKey = JSON.stringify(query);
  const [selectedView, setSelectedView] = useState(viewKey);
  if (selectedView !== viewKey) {
    setSelectedView(viewKey);
    selection.clear();
  }
  const picked = rows.filter((r) => selection.selected.has(r.id));
  const pickedIds = picked.map((r) => r.id);
  const names = new Map(rows.map((r) => [r.id, r.ref]));
  const triage = useTriage();
  const feedback = useCopyFeedback(scope);
  const merge = useMergeProblems(scope);
  const remove = useDeleteProblems(scope);
  const [open, setOpen] = useState<Open>(null);
  const close = () => {
    setOpen(null);
    merge.reset();
    remove.reset();
  };

  const act = async (targets: string[], choice: TriageChoice) => {
    close();
    if (await triage.run({ body: { ids: targets, ...choice }, names })) selection.clear();
  };

  const selectPage = () => {
    selection.clear();
    ids.slice(0, BULK_MAX).forEach((id) => selection.toggle(id, true));
  };

  const counts = q.data?.counts;
  const instance = scope.kind === "instance";
  return (
    <div className="space-y-4">
      <PageHeader title={instance ? "Tool problems" : `Tool problems in ${scope.name}`} description={LEAD} />
      {instance ? <FailedOperations /> : null}
      <Tabs
        variant="segmented"
        label="Status"
        idBase={TAB_BASE}
        value={view.tab}
        onValueChange={(tab) => set({ tab: tab as ListTab })}
        items={TABS.map((t) => ({
          value: t,
          label: (
            <>
              {t === "all" ? "All" : statusWords(t)}
              {counts ? <span className="tabular-nums text-muted"> {counts[t].toLocaleString("en-US")}</span> : null}
            </>
          ),
        }))}
      />
      {instance ? null : <WhoDecides />}
      <ListToolbar view={view} set={set} />
      {triage.ui}
      {feedback.ui}
      {instance ? (
        <BulkBar
          alwaysOn
          sticky
          count={pickedIds.length}
          onClear={selection.clear}
          onSelectAll={selectPage}
        >
          <BulkMenu label="Resolve" disabled={triage.busy}>
            <MenuItem onSelect={() => void act(pickedIds, { action: "resolve", resolve: { how: "now" } })}>Now</MenuItem>
            <MenuItem onSelect={() => void act(pickedIds, { action: "resolve", resolve: { how: "next_version" } })}>In the next version</MenuItem>
          </BulkMenu>
          <BulkMenu label="Ignore" disabled={triage.busy}>
            <MenuItem onSelect={() => void act(pickedIds, { action: "ignore", ignore: { until: "forever" } })}>Forever</MenuItem>
            {[7, 30, 90].map((days) => (
              <MenuItem key={days} onSelect={() => void act(pickedIds, { action: "ignore", ignore: { until: "date", days } })}>
                For {days} days
              </MenuItem>
            ))}
            <MenuItem onSelect={() => setOpen({ kind: "agents" })}>Until N more agents…</MenuItem>
          </BulkMenu>
          <Button type="button" size="sm" variant="outline" disabled={triage.busy} onClick={() => void act(pickedIds, { action: "unresolve" })}>
            Unresolve
          </Button>
          <Button type="button" size="sm" variant="outline" disabled={triage.busy} onClick={() => void act(pickedIds, { action: "review" })}>
            Mark reviewed
          </Button>
          <Button type="button" size="sm" variant="outline" disabled={triage.busy} onClick={() => setOpen({ kind: "merge" })}>
            Merge…
          </Button>
          <Button type="button" size="sm" variant="danger" disabled={triage.busy} onClick={() => setOpen({ kind: "delete" })}>
            Delete…
          </Button>
        </BulkBar>
      ) : null}
      <div role="tabpanel" id={tabPanelId(TAB_BASE, view.tab)} aria-labelledby={tabId(TAB_BASE, view.tab)} className="space-y-3">
        {q.isPending ? (
          <Loading variant="rows" label="Loading problems…" />
        ) : q.isError ? (
          <ErrorState error={q.error} onRetry={() => void q.refetch()} />
        ) : rows.length === 0 ? (
          <EmptyState title={filtered(view) ? "No problems match." : EMPTY[view.tab]} />
        ) : (
          <ProblemRows
            scope={scope}
            rows={rows}
            showStatus={view.tab === "all"}
            selected={selection.selected}
            onSelect={selection.toggle}
            canSelectMore={pickedIds.length < BULK_MAX}
            copying={feedback.busy}
            actions={{
              onResolve: (row) => setOpen({ kind: "resolve", row }),
              onIgnore: (row) => setOpen({ kind: "ignore", row }),
              onUnresolve: (row) => void act([row.id], { action: "unresolve" }),
              onCopy: (row) => feedback.copy(row.id),
            }}
          />
        )}
        {view.cursor || q.data?.next_cursor ? (
          <nav aria-label="Pages" className="flex flex-wrap gap-2">
            {view.cursor ? (
              <Button type="button" variant="outline" size="sm" onClick={() => set({ cursor: "" })}>
                First page
              </Button>
            ) : null}
            {q.data?.next_cursor ? (
              <Button type="button" variant="outline" size="sm" disabled={q.isFetching} onClick={() => set({ cursor: q.data.next_cursor ?? "" })}>
                Next page
              </Button>
            ) : null}
          </nav>
        ) : null}
      </div>
      {scope.kind === "instance" ? <ToolProblemSettings /> : <SharingSwitch orgId={scope.orgId} />}

      {open?.kind === "resolve" ? <ResolveDialog issue={open.row} onClose={close} onSubmit={(c) => void act([open.row.id], c)} /> : null}
      {open?.kind === "ignore" ? <IgnoreDialog issueRef={open.row.ref} onClose={close} onSubmit={(c) => void act([open.row.id], c)} /> : null}
      {open?.kind === "agents" ? <IgnoreAgentsDialog count={pickedIds.length} onClose={close} onSubmit={(c) => void act(pickedIds, c)} /> : null}
      {open?.kind === "merge" ? (
        <MergeDialog
          scope={scope}
          sources={picked}
          amongSources
          busy={merge.isPending}
          error={merge.error}
          onClose={close}
          onMerge={(from, into) =>
            merge.mutate(
              { ids: from, into },
              {
                onSuccess: () => {
                  close();
                  selection.clear();
                },
              },
            )
          }
        />
      ) : null}
      {open?.kind === "delete" ? (
        <DeleteDialog
          count={pickedIds.length}
          busy={remove.isPending}
          error={<ErrorNotice error={remove.error} />}
          onClose={close}
          onDelete={() =>
            remove.mutate(pickedIds, {
              onSuccess: () => {
                close();
                selection.clear();
              },
            })
          }
          onIgnoreInstead={() => void act(pickedIds, { action: "ignore", ignore: { until: "forever" } })}
        />
      ) : null}
    </div>
  );
}

function BulkMenu({ label, disabled, children }: { label: string; disabled: boolean; children: React.ReactNode }) {
  return (
    <Menu>
      <MenuTrigger asChild>
        <Button type="button" size="sm" variant="outline" disabled={disabled}>
          {label}
        </Button>
      </MenuTrigger>
      <MenuContent align="start">{children}</MenuContent>
    </Menu>
  );
}
