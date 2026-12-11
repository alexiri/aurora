"use client";

import Link from "next/link";
import { useState } from "react";

import { groupTitle } from "@/components/org/org-agents-list";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { ResponsiveTable } from "@/components/ui/responsive-table";
import { Segmented } from "@/components/ui/segmented";
import { useOrgComputers, type OrgComputer, type OrgComputersSort } from "@/lib/api/computers";
import { useWorkspaces } from "@/lib/api/queries";
import { sizeCell } from "@/lib/computer-size";
import { formatAge, formatDay } from "@/lib/format-date";
import { orgRoutes } from "@/lib/routes";

const SORTS: { value: OrgComputersSort; label: string }[] = [
  { value: "last_used", label: "Longest unused" },
  { value: "removal", label: "Next removal" },
  { value: "size", label: "Largest" },
  { value: "name", label: "Name" },
];

const WORD: Record<string, string> = { off: "Off", on: "On", starting: "Starting…", stopping: "Stopping…", failed: "Can't start" };

/** (FIX-375, D-596) "3 Dec 2026 (1 week ago)", or "Never" when the computer never ran. */
function lastUsed(c: OrgComputer): string {
  return c.last_used_at ? `${formatDay(c.last_used_at)} (${formatAge(c.last_used_at)})` : "Never";
}

/** What the "Files removed on" cell says: a date, or why there is none. */
function removal(c: OrgComputer, retention: number): string {
  if (c.removal_pending) return "Being removed";
  if (c.removal_at) return formatDay(c.removal_at);
  if (!c.has_files) return c.removed_at ? `Removed ${formatDay(c.removed_at)}` : "No files";
  if (retention === 0) return "Kept";
  if (c.state === "on") return "In use";
  return c.state === "starting" || c.state === "stopping" ? state(c) : "—";
}

function state(c: OrgComputer): string {
  return WORD[c.state] ?? c.state;
}

/**
 * (FIX-375, D-596, C-1278 (3), SEC-207) Organization › Agents › Computers: one row per hosted agent of the organization
 * (owners and admins; personal workspaces included): the computer's state, when it was last used and when its files go.
 * No actions: Keep files and Delete files now stay on the agent's page with their own rights.
 */
export function OrgComputers({ orgId, orgSlug }: { orgId: string; orgSlug: string }) {
  const [sort, setSort] = useState<OrgComputersSort>("last_used");
  const q = useOrgComputers(orgId, sort);
  // An agent links only when the viewer is one of its workspace's people (as the Agents tab does).
  const workspaces = useWorkspaces(orgId);
  const mine = new Set((workspaces.data?.items ?? []).filter((w) => w.my_role != null).map((w) => w.id));
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  if (q.isPending) return <Loading variant="rows" label="Loading computers…" />;
  const items = q.data.items;
  const days = q.data.retention_days;
  return (
    <div className="space-y-4" data-testid="org-computers">
      <p className="text-sm text-ink-2" data-testid="org-computers-header">
        {days === 0
          ? "Files are never removed for being unused."
          : `Removal after ${days} ${days === 1 ? "day" : "days"} unused, set by the administrators of this installation.`}
      </p>
      {items.length === 0 ? (
        <EmptyState title="No computers yet">An agent&apos;s computer shows up here once it has one.</EmptyState>
      ) : (
        <>
          <Segmented label="Sort computers by" value={sort} options={SORTS} onChange={setSort} />
          <ResponsiveTable
            caption="Computers of this organization"
            rows={items}
            rowKey={(c) => c.agent.id}
            title={{
              header: "Agent",
              cell: (c) =>
                mine.has(c.workspace.id) ? (
                  <Link href={`/o/${orgSlug}/w/${c.workspace.slug}/agents/${c.agent.handle}`} className="font-semibold text-ink underline-offset-2 hover:underline">
                    {c.agent.name}
                  </Link>
                ) : (
                  <span className="font-semibold text-ink">{c.agent.name}</span>
                ),
            }}
            columns={[
              {
                key: "workspace",
                header: "Workspace",
                cell: (c) => (
                  <Link href={orgRoutes(orgSlug).workspace(c.workspace.slug)} className="underline underline-offset-2">
                    {groupTitle(c.workspace)}
                  </Link>
                ),
              },
              { key: "computer", header: "Computer", cell: (c) => state(c) },
              { key: "used", header: "Last used", cell: (c) => (c.last_used_at ? <span title={formatDay(c.last_used_at)}>{lastUsed(c)}</span> : "Never") },
              {
                key: "size",
                header: "Size",
                cell: (c) => (
                  <span title={c.used_measured_at ? `Measured ${formatDay(c.used_measured_at)}` : undefined}>
                    {c.has_files ? sizeCell(c.used_bytes, c.used_complete) : "—"}
                  </span>
                ),
              },
              { key: "removal", header: "Files removed on", cell: (c) => removal(c, days) },
            ]}
          />
        </>
      )}
    </div>
  );
}

