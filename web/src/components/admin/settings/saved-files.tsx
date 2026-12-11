"use client";

import Link from "next/link";
import { useState } from "react";

import { EmptyState, ErrorState, Loading } from "@/components/states";
import { ResponsiveTable } from "@/components/ui/responsive-table";
import { Segmented } from "@/components/ui/segmented";
import { SettingsCard } from "@/components/ui/setting-field";
import { useAdminComputers, type AdminComputersRow, type AdminComputersSort } from "@/lib/api/computers";
import { formatBytes } from "@/lib/api/attachments";
import { formatAge, formatCount, formatDay } from "@/lib/format-date";
import { adminRoutes } from "@/lib/routes";

const SORTS: { value: AdminComputersSort; label: string }[] = [
  { value: "oldest_unused", label: "Longest unused" },
  { value: "next_removal", label: "Next removal" },
  { value: "computers", label: "Most computers" },
  { value: "size", label: "Largest" },
];

const plural = (n: number, one: string, many: string) => `${formatCount(n)} ${n === 1 ? one : many}`;

function day(iso: string | null | undefined, empty: string): string {
  return iso ? formatDay(iso) : empty;
}

/**
 * (FIX-375, D-596, C-1278 (4), SEC-207) Administration › Health & runners › Computers › Saved files: the totals of the whole
 * installation and one row per workspace. Counts and dates only: the API sends no agent and no person, and neither does
 * this table. Each organization name links to its page in Administration.
 */
export function SavedFiles() {
  const [sort, setSort] = useState<AdminComputersSort>("oldest_unused");
  const q = useAdminComputers(sort);
  return (
    <SettingsCard title="Saved files" description="What agents have saved on their computers, by workspace. Organization owners see their own agents' computers under their organization's Agents › Computers.">
      {q.isError ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : q.isPending ? (
        <Loading variant="rows" label="Loading saved files…" />
      ) : (
        <div className="space-y-4" data-testid="admin-computers">
          <p className="text-sm text-ink-2" data-testid="admin-computers-totals">
            {plural(q.data.totals.computers, "computer", "computers")} with files · {formatCount(q.data.totals.running)} in use now ·{" "}
            {plural(q.data.totals.removals_this_week, "removal", "removals")} due this week
            {q.data.totals.used_bytes != null
              ? ` · ${formatBytes(q.data.totals.used_bytes)} saved${q.data.totals.measured < q.data.totals.computers ? ` (${q.data.totals.measured} of ${q.data.totals.computers} measured)` : ""}`
              : ""}
            {q.data.retention_days === 0 ? " · files are never removed for being unused" : ""}
          </p>
          {q.data.items.length === 0 ? (
            <EmptyState title="No computers yet">Workspaces show up here once an agent in them has run.</EmptyState>
          ) : (
            <>
              <Segmented label="Sort workspaces by" value={sort} options={SORTS} onChange={setSort} />
              <ResponsiveTable<AdminComputersRow>
                caption="Saved files by workspace"
                rows={q.data.items}
                rowKey={(r) => r.workspace.id}
                title={{
                  header: "Organization",
                  cell: (r) => (
                    <Link href={adminRoutes.organization(r.org.id)} className="font-semibold text-link underline underline-offset-2" data-testid="admin-computers-row">
                      {r.org.name}
                    </Link>
                  ),
                }}
                columns={[
                  { key: "workspace", header: "Workspace", cell: (r) => (r.workspace.personal ? "Personal workspace" : r.workspace.name) },
                  { key: "computers", header: "Computers", cell: (r) => formatCount(r.computers) },
                  { key: "running", header: "In use", cell: (r) => formatCount(r.running) },
                  {
                    key: "oldest",
                    header: "Oldest unused",
                    cell: (r) => (r.oldest_last_used_at ? `${formatDay(r.oldest_last_used_at)} (${formatAge(r.oldest_last_used_at)})` : "—"),
                  },
                  { key: "next", header: "Next removal", cell: (r) => day(r.next_removal_at, "—") },
                  {
                    key: "size",
                    header: "Size",
                    cell: (r) =>
                      r.used_bytes == null
                        ? "Not measured"
                        : r.measured < r.computers
                          ? `${formatBytes(r.used_bytes)} (${r.measured} of ${r.computers} measured)`
                          : formatBytes(r.used_bytes),
                  },
                ]}
              />
            </>
          )}
        </div>
      )}
    </SettingsCard>
  );
}
