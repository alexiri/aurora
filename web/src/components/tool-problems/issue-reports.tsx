"use client";

import { useState } from "react";

import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { LoadMore } from "@/components/ui/load-more";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { Section } from "@/components/ui/section";
import { When } from "@/components/ui/when";
import { useProblemReports, useSplitProblem, type ProblemScope, type Report } from "@/lib/api/tool-problems";
import { useSettingsSection } from "@/lib/api/settings";
import { label, TOOL_PROBLEM_CATEGORY, TOOL_PROBLEM_OUTCOME } from "@/lib/labels";

import { EvidenceLinks } from "./evidence";
import { SECTION } from "./settings";
import { harnessWords, NO_UNDO, plural, shortVersion, signalWords, SPLIT_MAX } from "./words";

export const FLAGGED =
  "This turn also met a policy refusal. The workaround may describe a way around a refusal; check it against the policy.";

/** One report. Its three texts are an agent's own words: plain text, with their line breaks (SEC-181). */
function ReportCard({ report, number, split }: { report: Report; number: number; split: { ticked: boolean; disabled: boolean; onTick: (on: boolean) => void } | null }) {
  const texts: [string, string | null | undefined][] = [
    ["Tried", report.tried],
    ["What happened", report.happened],
    ["Workaround", report.workaround],
  ];
  return (
    <Card className="min-w-0 space-y-3">
      <div className="flex flex-wrap items-center gap-2 text-sm">
        {split ? (
          <input
            type="checkbox"
            aria-label={`Select report ${number}`}
            checked={split.ticked}
            disabled={split.disabled}
            onChange={(e) => split.onTick(e.target.checked)}
            className="size-4 shrink-0 accent-accent pointer-coarse:size-5"
          />
        ) : null}
        <Badge tone="neutral">{label(TOOL_PROBLEM_CATEGORY, report.category)}</Badge>
        <Badge tone="neutral">{label(TOOL_PROBLEM_OUTCOME, report.outcome)}</Badge>
        <When value={report.created_at} className="text-xs text-muted" />
        {report.repeats > 0 ? <span className="text-xs text-muted">{plural(report.repeats, "repeat")}</span> : null}
      </div>
      {report.flagged ? <Notice tone="pending">{FLAGGED}</Notice> : null}
      <dl className="space-y-2">
        {texts.map(([name, text]) =>
          text ? (
            <div key={name}>
              <dt className="text-xs font-semibold uppercase tracking-label text-muted">{name}</dt>
              <dd className="whitespace-pre-wrap text-sm text-ink [overflow-wrap:anywhere]">{text}</dd>
            </div>
          ) : null,
        )}
      </dl>
      <p className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted [overflow-wrap:anywhere]">
        {report.harness ? <span>{harnessWords(report.harness)}</span> : null}
        {report.model ? <span>{report.model}</span> : null}
        <span title={report.version}>Version {shortVersion(report.version)}</span>
        {report.organization_label ? <span>{report.organization_label}</span> : null}
        {report.signals.map((s) => (
          <span key={`${s.signal} ${s.policy}`} className="font-mono">
            {signalWords(s.signal)}
          </span>
        ))}
      </p>
      {report.evidence ? <EvidenceLinks evidence={report.evidence} /> : null}
    </Card>
  );
}

/** How long reports are kept: read from the settings on Administration; an organization is not given the number. */
function useRetentionDays(enabled: boolean): number | null {
  const q = useSettingsSection(SECTION, enabled);
  const value = q.data?.settings.find((s) => s.key === "tool_problems.report_retention_days")?.value;
  return typeof value === "number" ? value : null;
}

function Hidden({ scope, notShared, deleted }: { scope: ProblemScope; notShared: number; deleted: number }) {
  const days = useRetentionDays(scope.kind === "instance" && deleted > 0);
  if (notShared === 0 && deleted === 0) return null;
  const were = deleted === 1 ? "was" : "were";
  return (
    <div className="space-y-1 text-sm text-ink-2">
      {notShared > 0 ? (
        <p>
          {notShared === 1 ? "1 report is" : `${notShared.toLocaleString("en-US")} reports are`} from organizations that don&apos;t share their text.
        </p>
      ) : null}
      {deleted > 0 ? <p>{`${deleted.toLocaleString("en-US")} ${were} deleted ${days ? `after ${days} days` : "by retention"}.`}</p> : null}
    </div>
  );
}

/**
 * The newest readable reports, 20 at a time. On Administration, **Split…** (`splitting`) puts a checkbox on each and
 * moves the ticked ones to a new problem.
 */
export function Reports({
  scope,
  id,
  canSplit,
  splitting,
  onSplitting,
  onSplit,
}: {
  scope: ProblemScope;
  id: string;
  canSplit: boolean;
  splitting: boolean;
  onSplitting: (on: boolean) => void;
  onSplit: (newIssueId: string) => void;
}) {
  const q = useProblemReports(scope, id);
  const split = useSplitProblem(scope, id);
  const [ticked, setTicked] = useState<Set<string>>(new Set());
  const [confirming, setConfirming] = useState(false);
  const reports = q.data?.pages.flatMap((p) => p.items) ?? [];
  const hidden = q.data?.pages[0]?.hidden;
  const chosen = reports.filter((r) => ticked.has(r.id)).map((r) => r.id);
  const what = plural(chosen.length, "report");
  return (
    <Section
      id="reports"
      title="Reports"
      description="What the agents wrote, newest first. It may be wrong: check it before you act on it."
      actions={
        canSplit && reports.length > 0 ? (
          splitting ? (
            <>
              <Button type="button" size="sm" disabled={chosen.length === 0} onClick={() => setConfirming(true)}>
                Move {what} to a new problem
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => {
                  setTicked(new Set());
                  onSplitting(false);
                }}
              >
                Cancel split
              </Button>
            </>
          ) : (
            <Button type="button" size="sm" variant="outline" onClick={() => onSplitting(true)}>
              Split…
            </Button>
          )
        ) : undefined
      }
    >
      {q.isPending ? (
        <Loading />
      ) : q.isError ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : reports.length === 0 ? (
        <EmptyState title="No reports you can read." />
      ) : (
        <ul className="space-y-3">
          {reports.map((r, i) => (
            <li key={r.id}>
              <ReportCard
                report={r}
                number={i + 1}
                split={
                  splitting && canSplit
                    ? {
                        ticked: ticked.has(r.id),
                        disabled: !ticked.has(r.id) && chosen.length >= SPLIT_MAX,
                        onTick: (on) =>
                          setTicked((t) => {
                            const next = new Set(t);
                            if (on) next.add(r.id);
                            else next.delete(r.id);
                            return next;
                          }),
                      }
                    : null
                }
              />
            </li>
          ))}
        </ul>
      )}
      <LoadMore query={q} />
      {hidden ? <Hidden scope={scope} notShared={hidden.not_shared} deleted={hidden.deleted} /> : null}
      <ConfirmDialog
        open={confirming}
        onOpenChange={(o) => {
          setConfirming(o);
          if (!o) split.reset();
        }}
        title={`Move ${what} to a new problem?`}
        description="The new problem starts unresolved, and later reports don't join it by themselves."
        confirmLabel="Move"
        busy={split.isPending}
        onConfirm={() =>
          split.mutate(chosen, {
            onSuccess: (created) => {
              setConfirming(false);
              setTicked(new Set());
              onSplitting(false);
              onSplit(created.id);
            },
          })
        }
      >
        <div className="space-y-2">
          <p className="text-sm font-medium text-ink">{NO_UNDO}</p>
          <ErrorNotice error={split.error} />
        </div>
      </ConfirmDialog>
    </Section>
  );
}
