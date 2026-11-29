"use client";

import Link from "next/link";
import { useState } from "react";

import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Fold } from "@/components/ui/fold";
import { ResponsiveTable } from "@/components/ui/responsive-table";
import { useFailedOperations, type FailedOperation } from "@/lib/api/tool-problems";
import { label, TOOL_TARGET_KIND } from "@/lib/labels";
import { adminRoutes } from "@/lib/routes";

import { plural, shortVersion, signalWords } from "./words";

const DAYS = 7;
const n = (v: number) => v.toLocaleString("en-US");

/**
 * (C-1204) Administration only: the operations and platform tools whose calls failed most in the last 7 days, with or
 * without a report. Counts only. `agents` and `organizations` are the largest count of any single day, not a count over
 * the week, and the column says so ("Peak per day").
 */
export function FailedOperations() {
  const [opened, setOpened] = useState(false);
  return (
    <Fold summary={`Most failed operations (${DAYS} days)`} onToggle={(open) => open && setOpened(true)}>
      <div className="pt-3">{opened ? <Rows /> : null}</div>
    </Fold>
  );
}

function Rows() {
  const q = useFailedOperations(DAYS, true);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  const items = q.data.items;
  if (items.length === 0) return <EmptyState title={`No failed calls in the last ${DAYS} days.`} />;
  const key = (r: FailedOperation) => [r.target_kind, r.target, r.version ?? "", r.signal].join("\n");
  return (
    <ResponsiveTable
      fit
      caption={`Most failed operations in the last ${DAYS} days`}
      rows={items}
      rowKey={key}
      title={{
        header: "Operation",
        cell: (r) => (
          <span className="block min-w-0 [overflow-wrap:anywhere]">
            <span className="font-mono text-xs font-semibold text-ink">{r.target}</span>
            <span className="block text-xs text-muted">
              {label(TOOL_TARGET_KIND, r.target_kind)} · {signalWords(r.signal)}
            </span>
            {r.version ? (
              <span className="block text-xs text-muted" title={r.version}>
                Version {shortVersion(r.version)}
              </span>
            ) : null}
          </span>
        ),
      }}
      columns={[
        { key: "failed", header: "Failed", cell: (r) => n(r.failed) },
        { key: "recovered", header: "Recovered", cell: (r) => n(r.recovered) },
        { key: "unrecovered", header: "Not recovered", cell: (r) => n(r.unrecovered) },
        {
          key: "peak",
          header: "Peak per day",
          cell: (r) => (
            <span className="block text-xs text-ink-2">
              <span className="block whitespace-nowrap">{plural(r.agents, "agent")}</span>
              <span className="block whitespace-nowrap">{plural(r.organizations, "organization")}</span>
            </span>
          ),
        },
        {
          key: "issue",
          header: "Problem",
          cell: (r) =>
            r.issue ? (
              <Link href={adminRoutes.toolProblem(r.issue.id)} title={r.issue.title} className="font-semibold text-link underline-offset-2 hover:underline">
                {r.issue.ref}
              </Link>
            ) : (
              <span className="text-muted">No reports</span>
            ),
        },
      ]}
    />
  );
}
