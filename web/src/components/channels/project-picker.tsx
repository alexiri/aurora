"use client";

import { useEffect, useRef, useState } from "react";

import { CheckList } from "@/components/ui/check-list";
import { ErrorNotice } from "@/components/ui/notice";
import { matchesFilter } from "@/components/ui/picker-filter";
import type { components } from "@/lib/api/schema";
import { MAX_PROJECTS } from "@/lib/channels";

export interface Project {
  value: string;
  label: string;
}

/** The projects a probe offered; `truncated` when they are not all of them. */
export interface ProjectList {
  projects: Project[];
  truncated: boolean;
}

export function projectsOf(probe: components["schemas"]["PresenceProbe"] | null | undefined): ProjectList {
  return {
    projects: (probe?.choices as { projects?: Project[] } | null | undefined)?.projects ?? [],
    truncated: probe?.choices_truncated?.projects === true,
  };
}

/** A cut list is searched on the server once this much is typed and typing has stopped (probes are rate limited). */
const SEARCH_FROM = 2;
const SEARCH_AFTER_MS = 800;

/** "5 000", with a space that does not break. */
const count = (n: number): string => n.toLocaleString("en-US").replaceAll(",", String.fromCharCode(0xa0));

type Answer = { term: string; list: ProjectList; error?: never } | { term: string; list?: never; error: unknown };

/**
 * The projects a Jira agent listens in for mentions: a searchable multi-select of every project the account can browse,
 * at most 50 chosen. Two numbers are said apart: how many projects are offered, and how many may be chosen. A list the
 * probe cut is searched on the server through `search`; until it answers, the matches among those already here show.
 */
export function ProjectPicker({
  agentName,
  list,
  search,
  formatError,
  value,
  onChange,
}: {
  agentName: string;
  list: ProjectList;
  search: (text: string) => Promise<ProjectList>;
  formatError: (error: unknown) => string;
  value: string[];
  onChange: (v: string[]) => void;
}) {
  const [query, setQuery] = useState("");
  const [answer, setAnswer] = useState<Answer | null>(null);
  // The names of the chosen projects, so one found by a search keeps its name when the search is cleared.
  const [names, setNames] = useState<Record<string, string>>({});
  const term = query.trim();
  const remote = list.truncated && term.length >= SEARCH_FROM;

  const run = useRef(search);
  useEffect(() => {
    run.current = search;
  });
  useEffect(() => {
    if (!remote) return;
    let current = true;
    const timer = setTimeout(() => {
      setAnswer(null);
      run.current(term).then(
        (found) => current && setAnswer({ term, list: found }),
        (error: unknown) => current && setAnswer({ term, error }),
      );
    }, SEARCH_AFTER_MS);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [remote, term]);

  const answered = remote && answer?.term === term ? answer : null;
  let options: Project[];
  if (answered?.list) {
    options = answered.list.projects;
  } else if (term) {
    options = list.projects.filter((p) => matchesFilter(term, p.label, p.value));
  } else if (list.truncated) {
    // A chosen project beyond the cut is still listed, so it can be taken out.
    const here = new Set(list.projects.map((p) => p.value));
    const beyond = value.filter((v) => !here.has(v)).map((v) => ({ value: v, label: names[v] ?? v }));
    options = [...beyond, ...list.projects];
  } else {
    options = list.projects;
  }

  const offered = list.projects.length;
  let shown = "";
  if (!list.truncated) {
    if (offered === 1) shown = `Showing the 1 project ${agentName}'s account can browse`;
    else if (offered > 1) shown = `Showing all ${count(offered)} projects ${agentName}'s account can browse`;
  } else if (!term) {
    shown = `Showing the first ${count(offered)}; type to search the rest`;
  } else if (!remote) {
    shown = `Type at least ${SEARCH_FROM} characters to search all projects`;
  } else if (!answered) {
    shown = "Searching all projects…";
  } else if (answered.list) {
    const found = answered.list.projects.length;
    if (answered.list.truncated) shown = `Showing the first ${count(found)} matches; type more to narrow them`;
    else if (found > 0) shown = found === 1 ? "1 project matches" : `${count(found)} projects match`;
  } else {
    shown = `Only matches among the first ${count(offered)} projects are listed`;
  }
  // "No project matches" only when every project was looked at.
  const looked = !list.truncated || !term || !!answered?.list;

  return (
    <fieldset className="min-w-0 space-y-3" data-testid="tracker-attach-projects">
      <legend className="sr-only">Projects</legend>
      <p className="text-sm text-ink-2">
        Which projects should {agentName} listen in for mentions? Assignments reach it from anywhere.
      </p>
      <p role="status" className="text-sm text-ink-2">
        {shown}
      </p>
      <CheckList
        id="tracker-project-search"
        searchLabel="Search projects"
        search={{ query, onChange: setQuery }}
        options={options}
        value={value}
        onChange={(next) => {
          setNames((known) => ({ ...known, ...Object.fromEntries(options.filter((p) => next.includes(p.value)).map((p) => [p.value, p.label])) }));
          onChange(next);
        }}
        max={MAX_PROJECTS}
        status={`${agentName} can listen in up to ${MAX_PROJECTS} projects (${value.length} chosen)`}
        emptyText="This account can browse no projects."
        noMatchText={looked ? "No project matches." : ""}
      />
      <ErrorNotice error={answered?.error ?? null} format={formatError} />
    </fieldset>
  );
}
