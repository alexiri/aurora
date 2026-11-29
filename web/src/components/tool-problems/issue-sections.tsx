"use client";

import { BarChart } from "@/components/ui/bar-chart";
import { Badge } from "@/components/ui/badge";
import { Card } from "@/components/ui/card";
import { ItemList, ListRow, Section } from "@/components/ui/section";
import { StatTile } from "@/components/ui/stat-tile";
import { When } from "@/components/ui/when";
import type { HistoryEntry, Issue, ProblemScope } from "@/lib/api/tool-problems";
import { formatDay, formatExact } from "@/lib/format-date";
import { label, TOOL_PROBLEM_OUTCOME, TOOL_TARGET_KIND } from "@/lib/labels";
import { shortDay } from "@/lib/usage-format";
import { personName } from "@/lib/workspace-name";

import { harnessWords, historyWords, plural, shortVersion, signalWords } from "./words";

// Everything here that came from a report, an administrator or a package (titles, targets, maintainers, addresses,
// versions, models, notes, names) is a text node: never HTML, Markdown or a link (SEC-181).

const n = (v: number) => v.toLocaleString("en-US");

export function Numbers({ scope, issue }: { scope: ProblemScope; issue: Issue }) {
  const c = issue.counts;
  const tiles: [string, number][] = [
    ["Reports", c.reports],
    ["Repeats", c.repeats],
    ["Agents", c.agents],
    ["Workspaces", c.workspaces],
    ...(scope.kind === "instance" ? [["Organizations", c.organizations] as [string, number]] : []),
  ];
  const failed = scope.kind === "instance" ? issue.failed_calls : null;
  return (
    <Section id="numbers" title="Numbers">
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
        {tiles.map(([name, value]) => (
          <StatTile key={name} label={name} value={n(value)} />
        ))}
      </div>
      {scope.kind === "org" && issue.global ? (
        <p className="text-sm text-ink-2">
          All organizations: {plural(issue.global.reports, "report")} from {plural(issue.global.agents, "agent")} in{" "}
          {plural(issue.global.organizations, "organization")}
        </p>
      ) : null}
      <p className="text-sm text-ink-2">
        First seen <When value={issue.first_seen_at} /> · Last seen <When value={issue.last_seen_at} />
      </p>
      {failed ? (
        <p className="text-sm text-ink-2">
          Calls in the last {failed.days} days: {n(failed.failed)} failed, {n(failed.recovered)} recovered, {n(failed.unrecovered)} not recovered.
        </p>
      ) : null}
    </Section>
  );
}

/** The 30 UTC days that end today, oldest first, as the API's `daily` counts them. */
function days(values: readonly number[], now: Date) {
  const today = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate());
  return values.map((value, i) => {
    const key = new Date(today - (values.length - 1 - i) * 86_400_000).toISOString().slice(0, 10);
    return { key, label: shortDay(key), value };
  });
}

export function Graph({ daily }: { daily: readonly number[] }) {
  return (
    <Section id="graph" title="Reports, last 30 days" card>
      <BarChart data={days(daily, new Date())} format={n} unitLabel="Reports per day" />
    </Section>
  );
}

function Counts({ title, rows }: { title: string; rows: { key: string; name: string; hint?: string; count: number }[] }) {
  return (
    <Card className="min-w-0 space-y-2">
      <h3 className="text-sm font-semibold text-ink">{title}</h3>
      {rows.length === 0 ? <p className="text-sm text-muted">Nothing yet.</p> : null}
      <dl className="space-y-1">
        {rows.map((r) => (
          <div key={r.key} className="flex items-start justify-between gap-3 text-sm">
            <dt className="min-w-0 text-ink-2 [overflow-wrap:anywhere]" title={r.hint}>
              {r.name}
            </dt>
            <dd className="shrink-0 tabular-nums text-ink">{n(r.count)}</dd>
          </div>
        ))}
      </dl>
    </Card>
  );
}

export function Breakdowns({ issue }: { issue: Issue }) {
  const b = issue.breakdown;
  return (
    <Section id="breakdowns" title="Breakdowns">
      <div className="grid gap-3 md:grid-cols-3">
        <Counts
          title="Outcome"
          rows={(["worked_around", "retried_ok", "gave_up"] as const).map((o) => ({ key: o, name: label(TOOL_PROBLEM_OUTCOME, o), count: b.outcome[o] }))}
        />
        <Counts title="Version" rows={b.versions.map((v) => ({ key: v.version, name: shortVersion(v.version), hint: v.version, count: v.reports }))} />
        <Counts
          title="Harness and model"
          rows={b.models.map((m, i) => ({
            key: String(i),
            name: [harnessWords(m.harness), m.model].filter(Boolean).join(" · ") || "Not known",
            count: m.reports,
          }))}
        />
      </div>
    </Section>
  );
}

export function Affected({ issue }: { issue: Issue }) {
  return (
    <Section id="affected" title="Affected">
      <ItemList aria-label="Affected targets">
        {issue.targets_detail.map((t) => (
          <ListRow key={`${t.kind} ${t.target}`}>
            <div className="min-w-0 space-y-0.5 text-sm [overflow-wrap:anywhere]">
              <p>
                <span className="text-muted">{label(TOOL_TARGET_KIND, t.kind)} </span>
                <span className="font-mono text-xs font-semibold text-ink">{t.target}</span>
              </p>
              <p className="text-ink-2">Maintained by {t.maintainer.label}</p>
              {t.maintainer.url ? <p className="font-mono text-xs text-muted">{t.maintainer.url}</p> : null}
              {t.versions.length > 0 ? (
                <p className="text-xs text-muted">
                  Versions reported: {t.versions.map((v) => `${shortVersion(v.version)} (${plural(v.reports, "report")})`).join(", ")}
                </p>
              ) : null}
            </div>
          </ListRow>
        ))}
      </ItemList>
    </Section>
  );
}

export function Signals({ issue }: { issue: Issue }) {
  return (
    <Section id="signals" title="Error signals" description="The errors the reports' failed calls met, added up.">
      {issue.signals.length === 0 ? (
        <p className="text-sm text-muted">No failed calls came with these reports.</p>
      ) : (
        <ItemList aria-label="Error signals">
          {issue.signals.map((s) => (
            <ListRow key={`${s.signal} ${s.policy}`}>
              <span className="min-w-0 font-mono text-xs text-ink [overflow-wrap:anywhere]">{signalWords(s.signal)}</span>
              <span className="text-sm tabular-nums text-ink-2">{plural(s.count, "time")}</span>
              {s.policy ? <Badge tone="neutral">A policy decision</Badge> : null}
            </ListRow>
          ))}
        </ItemList>
      )}
    </Section>
  );
}

const whenWords = (iso: string) => formatDay(iso);

export function History({ entries, more }: { entries: readonly HistoryEntry[]; more: boolean }) {
  return (
    <Section id="history" title="History">
      <ItemList aria-label="History">
        {entries.map((e, i) => (
          <ListRow key={`${e.at} ${e.kind} ${i}`}>
            <div className="min-w-0 space-y-0.5 text-sm [overflow-wrap:anywhere]">
              <p className="font-medium text-ink">{historyWords(e, whenWords)}</p>
              <p className="text-xs text-muted">
                {e.by ? personName(e.by.display_name) : "Automatically"} · <span title={formatExact(e.at)}>{formatDay(e.at)}</span>
              </p>
              {e.note ? <p className="whitespace-pre-wrap text-ink-2">{e.note}</p> : null}
            </div>
          </ListRow>
        ))}
      </ItemList>
      {more ? <p className="text-sm text-muted">Older entries are not shown.</p> : null}
    </Section>
  );
}
