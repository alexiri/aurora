"use client";

import { useState, type FormEvent } from "react";

import { FormDialog } from "@/components/ui/confirm-dialog";
import { Field, inputClass } from "@/components/ui/field";
import { useEditProblem, type Issue, type ProblemScope } from "@/lib/api/tool-problems";
import type { components } from "@/lib/api/schema";

import { DESCRIPTION_MAX, TITLE_MAX } from "./words";

/**
 * (C-1201) Administration's **Edit title and description**. An empty title restores the automatic one, an empty
 * description clears it; only what changed is sent.
 */
export function EditDialog({ scope, issue, onClose }: { scope: ProblemScope; issue: Issue; onClose: () => void }) {
  const custom = issue.title === issue.automatic_title ? "" : issue.title;
  const [title, setTitle] = useState(custom);
  const [description, setDescription] = useState(issue.description ?? "");
  const edit = useEditProblem(scope, issue.id);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const body: components["schemas"]["ToolProblemPatch"] = {};
    if (title.trim() !== custom) body.title = title.trim() || null;
    if (description.trim() !== (issue.description ?? "")) body.description = description.trim() || null;
    if (Object.keys(body).length === 0) {
      onClose();
      return;
    }
    edit.mutate(body, { onSuccess: onClose });
  };
  return (
    <FormDialog open onOpenChange={(o) => !o && onClose()} title="Edit title and description" submitLabel="Save" busy={edit.isPending} error={edit.error} size="lg" onSubmit={submit}>
      <Field id="issue-title" label="Title (optional)" hint={`Empty uses the automatic title: ${issue.automatic_title}`}>
        <input id="issue-title" className={inputClass} maxLength={TITLE_MAX} value={title} onChange={(e) => setTitle(e.target.value)} />
      </Field>
      <Field id="issue-description" label="Description (optional)" hint="Plain text.">
        <textarea id="issue-description" className={inputClass} rows={5} maxLength={DESCRIPTION_MAX} value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
    </FormDialog>
  );
}
