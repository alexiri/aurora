"use client";

import { useState } from "react";

import { Field, inputClass } from "@/components/ui/field";
import { matchesFilter } from "@/components/ui/picker-filter";
import { MAX_PROJECTS } from "@/lib/channels";

export interface Project {
  value: string;
  label: string;
}

/** The projects a Jira agent listens in for mentions: a searchable multi-select of at most 50. */
export function ProjectPicker({
  agentName,
  projects,
  value,
  onChange,
}: {
  agentName: string;
  projects: Project[];
  value: string[];
  onChange: (v: string[]) => void;
}) {
  const [query, setQuery] = useState("");
  const shown = projects.filter((p) => matchesFilter(query, p.label, p.value));
  const full = value.length >= MAX_PROJECTS;
  return (
    <fieldset className="min-w-0 space-y-3" data-testid="tracker-attach-projects">
      <legend className="sr-only">Projects</legend>
      <p className="text-sm text-ink-2">
        Which projects should {agentName} listen in for mentions? Assignments reach it from anywhere.
      </p>
      <Field id="tracker-project-search" label="Search projects">
        <input id="tracker-project-search" type="search" className={inputClass} autoComplete="off" value={query} onChange={(e) => setQuery(e.target.value)} />
      </Field>
      <p role="status" className="text-xs text-muted">
        {value.length} of {MAX_PROJECTS} chosen
      </p>
      {projects.length === 0 ? (
        <p className="text-sm text-muted">This account can browse no projects.</p>
      ) : shown.length === 0 ? (
        <p className="text-sm text-muted">No project matches.</p>
      ) : (
        <ul className="max-h-60 space-y-1 overflow-y-auto rounded-control border border-line p-2">
          {shown.map((p) => {
            const on = value.includes(p.value);
            return (
              <li key={p.value}>
                <label className="flex min-h-9 items-center gap-2.5 text-sm text-ink">
                  <input
                    type="checkbox"
                    className="size-4 shrink-0 accent-accent"
                    checked={on}
                    disabled={!on && full}
                    onChange={(e) => onChange(e.target.checked ? [...value, p.value] : value.filter((v) => v !== p.value))}
                  />
                  <span className="min-w-0 break-words">{p.label}</span>
                </label>
              </li>
            );
          })}
        </ul>
      )}
    </fieldset>
  );
}
