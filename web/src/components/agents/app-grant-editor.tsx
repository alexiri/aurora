"use client";

import { GrantFormEnd, useGrantDraft } from "@/components/agents/grant-editor";
import { GrantForm } from "@/components/grants/grant-form";
import { ErrorState, Loading } from "@/components/states";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { appDisplayName } from "@/lib/api/app-name";
import { appRestrictions, useApp, type AppSummary } from "@/lib/api/apps";
import { useGrantApp } from "@/lib/api/credential-grants";
import type { Tool } from "@/lib/grant-editor";

/**
 * (FIX-154, C-897) The grant editor for a credential-free app that has no connection yet: the same `GrantForm`, saved
 * through `PUT …/grants/apps/{app}`, which creates (or reuses) the workspace's connection in the same step.
 */
export function AppGrantEditor({
  agentId,
  wsId,
  app,
  onClose,
}: {
  agentId: string;
  wsId: string;
  app: AppSummary;
  onClose: () => void;
}) {
  const name = appDisplayName(app);
  return (
    <Dialog open onOpenChange={(o) => (o ? undefined : onClose())}>
      <DialogContent title={`Access to ${name}`} description="No sign-in needed. What this agent may do with the app." size="lg">
        <Loader agentId={agentId} wsId={wsId} app={app} onClose={onClose} />
      </DialogContent>
    </Dialog>
  );
}

function Loader({ agentId, wsId, app, onClose }: { agentId: string; wsId: string; app: AppSummary; onClose: () => void }) {
  const detail = useApp(app.app_id, wsId);
  if (detail.isPending) return <Loading />;
  if (detail.isError) return <ErrorState error={detail.error} onRetry={() => detail.refetch()} />;
  return (
    <Form
      agentId={agentId}
      app={app}
      appName={appDisplayName(detail.data)}
      tools={detail.data.tools as Tool[]}
      restrictions={appRestrictions(null, detail.data)}
      onClose={onClose}
    />
  );
}

function Form({
  agentId,
  app,
  appName,
  tools,
  restrictions,
  onClose,
}: {
  agentId: string;
  app: AppSummary;
  appName: string;
  tools: Tool[];
  restrictions: { custom_only: boolean; block_untooled: boolean; block_untooled_writes?: boolean };
  onClose: () => void;
}) {
  const put = useGrantApp(agentId);
  const { value, change, errors, customOnly, problem, submit } = useGrantDraft(tools, null, restrictions.custom_only);

  return (
    <form
      onSubmit={(e) => submit(e, (body, handlers) => put.mutate({ appId: app.app_id, body }, { onSuccess: onClose, ...handlers }))}
      className="space-y-4"
      aria-label={`Access to ${appName}`}
    >
      <GrantForm
        appName={appName}
        tools={tools}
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
