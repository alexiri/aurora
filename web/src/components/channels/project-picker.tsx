"use client";

import { CheckList } from "@/components/ui/check-list";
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
  return (
    <fieldset className="min-w-0 space-y-3" data-testid="tracker-attach-projects">
      <legend className="sr-only">Projects</legend>
      <p className="text-sm text-ink-2">
        Which projects should {agentName} listen in for mentions? Assignments reach it from anywhere.
      </p>
      <CheckList
        id="tracker-project-search"
        searchLabel="Search projects"
        options={projects}
        value={value}
        onChange={onChange}
        max={MAX_PROJECTS}
        status={`${value.length} of ${MAX_PROJECTS} chosen`}
        emptyText="This account can browse no projects."
        noMatchText="No project matches."
      />
    </fieldset>
  );
}
