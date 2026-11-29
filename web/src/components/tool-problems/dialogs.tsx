"use client";

import { useState, type FormEvent, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { ConfirmDialog, FormDialog } from "@/components/ui/confirm-dialog";
import { Field, inputClass } from "@/components/ui/field";
import { Loading } from "@/components/states";
import { useProblemSearch, type IssueRow, type ProblemScope, type TriageRequest } from "@/lib/api/tool-problems";

import { IGNORE_AGENTS_DEFAULT, IGNORE_AGENTS_MAX, NO_UNDO, NOTE_MAX, problems, statusWords, versionProblem } from "./words";

/** What a dialog decides: the parts of the triage body besides the ids. */
export type TriageChoice = Omit<TriageRequest, "ids">;

const NOTE_LABEL = "The commit or merge request with the fix (optional)";

function NoteField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <Field id="problem-note" label={NOTE_LABEL} hint="One line, shown in this dashboard's history.">
      <input id="problem-note" className={inputClass} maxLength={NOTE_MAX} value={value} onChange={(e) => onChange(e.target.value)} />
    </Field>
  );
}

const withNote = (choice: TriageChoice, note: string): TriageChoice => {
  const n = note.trim();
  return n ? { ...choice, note: n } : choice;
};

/** **Resolve** one issue: now, in the next version, or in a version (validated by the target's kind). */
export function ResolveDialog({
  issue,
  onClose,
  onSubmit,
}: {
  issue: Pick<IssueRow, "ref" | "target_kind">;
  onClose: () => void;
  onSubmit: (choice: TriageChoice) => void;
}) {
  const [how, setHow] = useState<"now" | "next_version" | "version">("now");
  const [version, setVersion] = useState("");
  const [note, setNote] = useState("");
  const [error, setError] = useState<string | undefined>();
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (how === "version") {
      const problem = versionProblem(version, issue.target_kind);
      if (problem) {
        setError(problem);
        return;
      }
    }
    onSubmit(withNote({ action: "resolve", resolve: how === "version" ? { how, version: version.trim() } : { how } }, note));
  };
  return (
    <FormDialog open onOpenChange={(o) => !o && onClose()} title={`Resolve ${issue.ref}`} submitLabel="Resolve" onSubmit={submit}>
      <ChoiceCards
        legend="Resolved when"
        value={how}
        onChange={(v) => {
          setHow(v as typeof how);
          setError(undefined);
        }}
        options={[
          { value: "now", label: "Now" },
          { value: "next_version", label: "In the next version" },
          { value: "version", label: "In version…" },
        ]}
      />
      {how === "version" ? (
        <Field
          id="resolve-version"
          label="Version"
          error={error}
          hint={issue.target_kind === "library_skill" ? "The commit with the fix." : "The first version with the fix."}
        >
          <input id="resolve-version" className={inputClass} maxLength={100} value={version} onChange={(e) => setVersion(e.target.value)} />
        </Field>
      ) : null}
      <NoteField value={note} onChange={setNote} />
    </FormDialog>
  );
}

const agentsValid = (n: string) => /^\d+$/.test(n) && Number(n) >= 1 && Number(n) <= IGNORE_AGENTS_MAX;

function AgentsField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <Field
      id="ignore-agents"
      label="More agents"
      hint="It comes back once this many agents that hadn't reported it do."
      error={agentsValid(value) ? undefined : `Write a number from 1 to ${IGNORE_AGENTS_MAX}.`}
    >
      <input
        id="ignore-agents"
        type="number"
        min={1}
        max={IGNORE_AGENTS_MAX}
        className={inputClass}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
    </Field>
  );
}

type IgnoreUntil = "forever" | "d7" | "d30" | "d90" | "agents";

/** **Ignore** one issue: forever, for 7, 30 or 90 days, or until more agents report it. */
export function IgnoreDialog({ issueRef, onClose, onSubmit }: { issueRef: string; onClose: () => void; onSubmit: (choice: TriageChoice) => void }) {
  const [until, setUntil] = useState<IgnoreUntil>("forever");
  const [agents, setAgents] = useState(String(IGNORE_AGENTS_DEFAULT));
  const [note, setNote] = useState("");
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (until === "agents" && !agentsValid(agents)) return;
    const ignore =
      until === "forever"
        ? { until: "forever" }
        : until === "agents"
          ? { until: "agents", agents: Number(agents) }
          : { until: "date", days: Number(until.slice(1)) };
    onSubmit(withNote({ action: "ignore", ignore }, note));
  };
  return (
    <FormDialog open onOpenChange={(o) => !o && onClose()} title={`Ignore ${issueRef}`} submitLabel="Ignore" onSubmit={submit}>
      <ChoiceCards
        legend="Ignore it"
        value={until}
        onChange={(v) => setUntil(v as IgnoreUntil)}
        options={[
          { value: "forever", label: "Forever" },
          { value: "d7", label: "For 7 days" },
          { value: "d30", label: "For 30 days" },
          { value: "d90", label: "For 90 days" },
          { value: "agents", label: "Until more agents report it" },
        ]}
      />
      {until === "agents" ? <AgentsField value={agents} onChange={setAgents} /> : null}
      <NoteField value={note} onChange={setNote} />
    </FormDialog>
  );
}

/** The bulk bar's "Until N more agents": only the number. */
export function IgnoreAgentsDialog({ count, onClose, onSubmit }: { count: number; onClose: () => void; onSubmit: (choice: TriageChoice) => void }) {
  const [agents, setAgents] = useState(String(IGNORE_AGENTS_DEFAULT));
  return (
    <FormDialog
      open
      onOpenChange={(o) => !o && onClose()}
      title={`Ignore ${problems(count)}`}
      submitLabel="Ignore"
      submitDisabled={!agentsValid(agents)}
      onSubmit={(e) => {
        e.preventDefault();
        onSubmit({ action: "ignore", ignore: { until: "agents", agents: Number(agents) } });
      }}
    >
      <AgentsField value={agents} onChange={setAgents} />
    </FormDialog>
  );
}

/** The warning of a delete, in the spec's words. It is always shown (SEC-181 review). */
export const deleteWarning = (n: number) =>
  n === 1
    ? "Deletes 1 problem and its reports. A later report opens a problem again as new. To hide it instead, Ignore it."
    : `Deletes ${n} problems and their reports. A later report opens a problem again as new. To hide them instead, Ignore them.`;

export function DeleteDialog({
  count,
  busy,
  error,
  onClose,
  onDelete,
  onIgnoreInstead,
}: {
  count: number;
  busy: boolean;
  error?: ReactNode;
  onClose: () => void;
  onDelete: () => void;
  onIgnoreInstead: () => void;
}) {
  return (
    <ConfirmDialog
      open
      onOpenChange={(o) => !o && onClose()}
      title={`Delete ${problems(count)}?`}
      description={deleteWarning(count)}
      confirmLabel="Delete"
      danger
      busy={busy}
      onConfirm={onDelete}
    >
      <div className="space-y-3">
        <p className="text-sm font-medium text-ink">{NO_UNDO}</p>
        {error}
        <Button type="button" variant="outline" size="sm" onClick={onIgnoreInstead}>
          Ignore instead
        </Button>
      </div>
    </ConfirmDialog>
  );
}

type Destination = Pick<IssueRow, "id" | "ref" | "title" | "status">;

/**
 * **Merge…**: choose the destination among the ticked issues or by search, and read which status it keeps. `sources`
 * are the issues to merge; the one chosen as destination is not one of them.
 */
export function MergeDialog({
  scope,
  sources,
  /** Whether the destination may be one of the sources (the bulk bar: yes; "Merge into…" on an issue: no). */
  amongSources,
  busy,
  error,
  onClose,
  onMerge,
}: {
  scope: ProblemScope;
  sources: Destination[];
  amongSources: boolean;
  busy: boolean;
  error: unknown;
  onClose: () => void;
  onMerge: (ids: string[], into: string) => void;
}) {
  const [q, setQ] = useState("");
  const [into, setInto] = useState<Destination | null>(null);
  const search = useProblemSearch(scope, q.trim(), q.trim().length > 0);
  const own = amongSources ? sources : [];
  const sourceIds = new Set(sources.map((s) => s.id));
  const found = (search.data?.items ?? []).filter((r) => !sourceIds.has(r.id));
  const options = [...own, ...(q.trim() ? found : [])];
  if (into && !options.some((o) => o.id === into.id)) options.push(into);
  const ids = into ? sources.map((s) => s.id).filter((id) => id !== into.id) : [];
  return (
    <FormDialog
      open
      onOpenChange={(o) => !o && onClose()}
      title={amongSources ? "Merge problems" : `Merge ${sources[0]?.ref ?? ""} into…`}
      submitLabel="Merge"
      submitDisabled={!into || ids.length === 0}
      busy={busy}
      error={error}
      size="lg"
      onSubmit={(e) => {
        e.preventDefault();
        if (into && ids.length > 0) onMerge(ids, into.id);
      }}
    >
      <Field id="merge-search" label="Find another problem">
        <input id="merge-search" type="search" className={inputClass} maxLength={100} value={q} onChange={(e) => setQ(e.target.value)} />
      </Field>
      {q.trim() && search.isPending ? <Loading /> : null}
      <fieldset className="min-w-0 space-y-1">
        <legend className="mb-1 text-sm font-medium text-ink">Destination</legend>
        {options.length === 0 ? <p className="text-sm text-ink-2">Search for the problem to merge into.</p> : null}
        {options.map((o) => (
          <label key={o.id} className="flex min-h-9 items-start gap-2 text-sm text-ink">
            <input type="radio" name="merge-into" className="mt-1 size-4 shrink-0 accent-accent" checked={into?.id === o.id} onChange={() => setInto(o)} />
            <span className="min-w-0 [overflow-wrap:anywhere]">
              <span className="font-semibold">{o.ref}</span> {o.title}
            </span>
          </label>
        ))}
      </fieldset>
      {into ? (
        <div className="space-y-1">
          <p className="text-sm text-ink [overflow-wrap:anywhere]">{`Reports join ${into.ref} ${into.title}, which keeps its status: ${statusWords(into.status)}.`}</p>
          <p className="text-sm font-medium text-ink">{NO_UNDO}</p>
        </div>
      ) : null}
    </FormDialog>
  );
}

