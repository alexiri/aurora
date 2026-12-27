"use client";

import { useState, type FormEvent } from "react";

import { GrantForm } from "@/components/grants/grant-form";
import { ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { Dialog, DialogClose, DialogContent } from "@/components/ui/dialog";
import { Notice } from "@/components/ui/notice";
import { useApp, appRestrictions, type Connection, type HasAppRestrictions } from "@/lib/api/apps";
import { appDisplayName } from "@/lib/api/app-name";
import { usePutAgentConnectionGrant, type ConnectionGrant } from "@/lib/api/credential-grants";
import {
  grantValueBody,
  grantValueProblem,
  initialDecisions,
  initialGrantValue,
  inertToolIds,
  mapGrantError,
  splitByScopes,
  toolsForMethod,
  type GrantErrors,
  type GrantValue,
  type Tool,
} from "@/lib/grant-editor";

/** The grant editor dialog of one agent's connection: `GrantForm` plus its save (`PUT`). */
export function GrantEditor({
  agentId,
  wsId,
  connection,
  grant,
  restrictions,
  open,
  onOpenChange,
}: {
  agentId: string;
  /** The workspace the agent lives in: an organization connection has none of its own, the app detail needs one. */
  wsId: string;
  connection: Connection;
  grant: ConnectionGrant | null;
  /** The grant (or any item) carrying `app_restrictions`, as the API sends it (C-410). */
  restrictions?: HasAppRestrictions | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        title={`Access to ${connection.label}`}
        description="What this agent may do through the connection."
        size="lg"
      >
        {open ? (
          <EditorLoader agentId={agentId} wsId={wsId} connection={connection} grant={grant} restrictions={restrictions} onClose={() => onOpenChange(false)} />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function EditorLoader({
  agentId,
  wsId,
  connection,
  grant,
  restrictions,
  onClose,
}: {
  agentId: string;
  wsId: string;
  connection: Connection;
  grant: ConnectionGrant | null;
  restrictions?: HasAppRestrictions | null;
  onClose: () => void;
}) {
  const app = useApp(connection.app_id, connection.workspace_id ?? wsId);
  if (app.isPending) return <Loading />;
  if (app.isError) return <ErrorState error={app.error} onRetry={() => app.refetch()} />;
  return (
    <EditorForm
      agentId={agentId}
      connection={connection}
      grant={grant}
      tools={splitByScopes(toolsForMethod(app.data.tools, connection.connect_method), connection.scopes).usable}
      unavailable={splitByScopes(toolsForMethod(app.data.tools, connection.connect_method), connection.scopes).unavailable}
      appName={appDisplayName(app.data)}
      restrictions={appRestrictions(restrictions, app.data)}
      onClose={onClose}
    />
  );
}

function EditorForm({
  agentId,
  connection,
  grant,
  tools,
  unavailable,
  appName,
  restrictions,
  onClose,
}: {
  agentId: string;
  connection: Connection;
  grant: ConnectionGrant | null;
  tools: Tool[];
  /** (FIX-136) Tools the connection's token cannot serve. */
  unavailable: Tool[];
  appName: string;
  restrictions: { custom_only: boolean; block_untooled: boolean; block_untooled_writes?: boolean };
  onClose: () => void;
}) {
  const put = usePutAgentConnectionGrant(agentId);
  const { value, change, errors, customOnly, problem, submit } = useGrantDraft(tools, grant, restrictions.custom_only);
  const inert = inertToolIds(tools, grant);

  return (
    <form
      onSubmit={(e) => submit(e, (body, handlers) => put.mutate({ connectionId: connection.id, body }, { onSuccess: onClose, ...handlers }))}
      className="space-y-4"
      aria-label={`Access to ${connection.label}`}
    >
      {connection.access === "read" ? (
        <Notice tone="pending" role="status">
          Read-only connection: Aurora blocks every write tool through it, whatever you choose below. Change it on the
          connection.
        </Notice>
      ) : null}
      <GrantForm
        appName={appName}
        tools={tools}
        inert={inert}
        unavailable={unavailable}
        customOnly={customOnly}
        blockUntooled={restrictions.block_untooled}
        blockUntooledWrites={restrictions.block_untooled_writes}
        value={value}
        onChange={change}
        errors={errors}
        disabled={put.isPending}
      />
      <GrantFormEnd errors={errors} error={put.error} isError={put.isError} pending={put.isPending} problem={problem} />
    </form>
  );
}

type SaveHandlers = { onError: (err: unknown) => void };

/** What a grant form edits before it is saved: the value, the errors of the last save and whether only Custom is open. */
export function useGrantDraft(tools: Tool[], grant: ConnectionGrant | null, appCustomOnly: boolean) {
  // `custom_only` from `app_restrictions`, or learned from a 422 `full_grant_forbidden` on save.
  const [learnedCustomOnly, setLearnedCustomOnly] = useState(false);
  const customOnly = appCustomOnly || learnedCustomOnly;
  // Full is preselected unless the app is custom-only (`initialGrantValue`).
  const [value, setValue] = useState<GrantValue>(() => initialGrantValue(tools, grant, appCustomOnly));
  const [errors, setErrors] = useState<GrantErrors>({ tools: {} });
  const problem = grantValueProblem(value, customOnly);

  // An edit clears the error of what it touched (a row, the timeout field).
  const change = (next: GrantValue) => {
    setErrors((e) => {
      const rows = { ...e.tools };
      for (const id of Object.keys(next.decisions)) if (next.decisions[id] !== value.decisions[id]) rows[id] = "";
      return { ...e, tools: rows, timeout: next.timeout !== value.timeout ? undefined : e.timeout };
    });
    setValue(next);
  };

  function submit(e: FormEvent, save: (body: ReturnType<typeof grantValueBody>, handlers: SaveHandlers) => void) {
    e.preventDefault();
    setErrors({ tools: {} });
    save(grantValueBody(value, customOnly), {
      onError: (err) => {
        const mapped = mapGrantError(err, tools, value.decisions);
        if (mapped.customOnly) {
          setLearnedCustomOnly(true);
          setValue({ mode: "custom", decisions: initialDecisions(tools, null), timeout: "" });
        }
        setErrors(mapped);
      },
    });
  }

  return { value, change, errors, customOnly, problem, submit };
}

/** The end of a grant form: what the save said, then Cancel and Save access. */
export function GrantFormEnd({
  errors,
  error,
  isError,
  pending,
  problem,
}: {
  errors: GrantErrors;
  error: unknown;
  isError: boolean;
  pending: boolean;
  problem: ReturnType<typeof grantValueProblem>;
}) {
  return (
    <>
      {errors.general ? (
        <Notice tone="danger" role="alert">
          {errors.general}
        </Notice>
      ) : null}
      {isError && !errors.general && !errors.timeout && !errors.customOnly && Object.values(errors.tools).every((v) => !v) ? (
        <ErrorState error={error} />
      ) : null}
      <div className="flex flex-wrap justify-end gap-2">
        <DialogClose asChild>
          <Button type="button" variant="outline">
            Cancel
          </Button>
        </DialogClose>
        <Button type="submit" disabled={pending || problem !== null}>
          {pending ? "Saving…" : "Save access"}
        </Button>
      </div>
    </>
  );
}
