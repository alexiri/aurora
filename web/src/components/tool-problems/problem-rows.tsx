"use client";

import Link from "next/link";
import { useId } from "react";

import { Badge } from "@/components/ui/badge";
import { BulkCheckbox } from "@/components/ui/bulk-bar";
import { Button } from "@/components/ui/button";
import { CopyIcon, MoreIcon } from "@/components/ui/icons";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { ResponsiveTable, type ResponsiveColumn } from "@/components/ui/responsive-table";
import { Sparkline } from "@/components/ui/sparkline";
import { When } from "@/components/ui/when";
import type { IssueRow, ProblemScope } from "@/lib/api/tool-problems";

import { ProblemBadges } from "./badges";
import { issueHref, shortVersion, statusWords } from "./words";

export const SPARK_LABEL = "Reports per day, last 30 days";

export interface RowActions {
  onResolve: (row: IssueRow) => void;
  onIgnore: (row: IssueRow) => void;
  onUnresolve: (row: IssueRow) => void;
  onCopy: (row: IssueRow) => void;
}

const n = (v: number) => v.toLocaleString("en-US");
const menuId = (base: string, row: IssueRow) => `${base}-menu-${row.id}`;

/** The versions most reported, "1.6.0 (10), 1.5.0 (2)". A library's commit is shortened; its full one is the title. */
function Versions({ versions }: { versions: IssueRow["versions"] }) {
  if (versions.length === 0) return null;
  return (
    <span className="block text-xs text-muted">
      Versions:{" "}
      {versions.slice(0, 3).map((v, i) => (
        <span key={v.version} title={v.version}>
          {i > 0 ? ", " : ""}
          {shortVersion(v.version)} ({n(v.reports)})
        </span>
      ))}
    </span>
  );
}

function TitleCell({ scope, row, showStatus, selected, onSelect, canSelect, menu }: { scope: ProblemScope; row: IssueRow; showStatus: boolean; selected: boolean; onSelect: (on: boolean) => void; canSelect: boolean; menu?: string }) {
  return (
    <span className="flex min-w-0 items-start gap-2 stack:min-w-48">
      {scope.kind === "instance" ? (
        <span className="mt-0.5">
          <BulkCheckbox alwaysOn name={row.ref} checked={selected} disabled={!selected && !canSelect} onChange={onSelect} />
        </span>
      ) : null}
      <span className="block min-w-0 space-y-1 [overflow-wrap:anywhere]">
        <Link href={issueHref(scope, row.id)} className="block font-semibold text-ink underline-offset-2 hover:underline">
          {row.title}
        </Link>
        <span className="block font-mono text-xs text-muted">{row.targets.join(", ")}</span>
        <Versions versions={row.versions} />
        <span className="flex flex-wrap items-center gap-1.5 text-xs text-muted">
          <span>{row.ref}</span>
          {showStatus ? <Badge tone="neutral">{statusWords(row.status)}</Badge> : null}
          <ProblemBadges badges={row.badges} actionId={menu} />
        </span>
      </span>
    </span>
  );
}

/** The list: a table on a desktop, a card per issue on a phone. Triage (ticks, the row menu) is Administration's only. */
export function ProblemRows({
  scope,
  rows,
  showStatus,
  selected,
  onSelect,
  canSelectMore,
  copying,
  actions,
}: {
  scope: ProblemScope;
  rows: IssueRow[];
  showStatus: boolean;
  selected: ReadonlySet<string>;
  onSelect: (id: string, on: boolean) => void;
  canSelectMore: boolean;
  copying: string | null;
  actions: RowActions;
}) {
  const base = useId().replace(/:/g, "");
  const columns: ResponsiveColumn<IssueRow>[] = [
    // Few, short columns: the table fits its card at 1280 px, the row's actions included.
    { key: "spark", header: "30 days", cell: (r) => <Sparkline label={SPARK_LABEL} values={r.daily} /> },
    { key: "agents", header: "Agents", cell: (r) => n(r.counts.agents) },
    ...(scope.kind === "instance" ? [{ key: "orgs", header: "Organizations", cell: (r: IssueRow) => n(r.counts.organizations) }] : []),
    { key: "reports", header: "Reports", cell: (r) => n(r.counts.reports) },
    {
      key: "seen",
      header: "Seen",
      cell: (r) => (
        <span className="block text-xs text-ink-2">
          <span className="block whitespace-nowrap">
            First <When value={r.first_seen_at} />
          </span>
          <span className="block whitespace-nowrap">
            Last <When value={r.last_seen_at} />
          </span>
        </span>
      ),
    },
  ];
  return (
    <ResponsiveTable
      fit
      caption="Tool problems"
      rows={rows}
      rowKey={(r) => r.id}
      title={{
        header: "Problem",
        cell: (r) => (
          <TitleCell
            scope={scope}
            row={r}
            showStatus={showStatus}
            selected={selected.has(r.id)}
            canSelect={canSelectMore}
            onSelect={(on) => onSelect(r.id, on)}
            menu={scope.kind === "instance" ? menuId(base, r) : undefined}
          />
        ),
      }}
      columns={columns}
      actions={(r) => (
        <span className="inline-flex items-center gap-1">
          <Button type="button" size="sm" variant="ghost" aria-label={`Copy feedback for ${r.ref}`} title="Copy feedback" disabled={copying === r.id} onClick={() => actions.onCopy(r)}>
            <CopyIcon aria-hidden="true" className="size-4" />
          </Button>
          {scope.kind === "instance" ? (
            <Menu>
              <MenuTrigger asChild>
                <Button id={menuId(base, r)} type="button" size="sm" variant="outline" aria-label={`More actions for ${r.ref}`}>
                  <MoreIcon aria-hidden="true" className="size-4" />
                </Button>
              </MenuTrigger>
              <MenuContent align="end">
                <MenuItem onSelect={() => actions.onResolve(r)}>Resolve…</MenuItem>
                {r.status === "unresolved" ? (
                  <MenuItem onSelect={() => actions.onIgnore(r)}>Ignore…</MenuItem>
                ) : (
                  <MenuItem onSelect={() => actions.onUnresolve(r)}>Unresolve</MenuItem>
                )}
                <MenuItem onSelect={() => actions.onCopy(r)}>Copy feedback</MenuItem>
              </MenuContent>
            </Menu>
          ) : null}
        </span>
      )}
    />
  );
}
