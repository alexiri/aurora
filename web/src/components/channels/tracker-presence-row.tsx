"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { RenewalLine } from "@/components/accounts/renewal-line";
import { ConnectDialog } from "@/components/apps/connect-dialog";
import { Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { ConfirmDialog, FormDialog } from "@/components/ui/confirm-dialog";
import { ErrorNotice } from "@/components/ui/notice";
import { StatusLine } from "@/components/ui/status-line";
import { accountKeys } from "@/lib/api/accounts";
import { probePresence, useConnection, useDetachPresence, usePatchPresence, useReattachPresence, type Presence } from "@/lib/api/channels";
import type { ConnectorInfo } from "@/lib/api/connectors";
import { useOrg } from "@/lib/api/queries";
import { attachErrorText, tagLine, trackerStateText } from "@/lib/channels";

import { isPaused, PausedPresence } from "./presence-paused";
import { ProjectPicker, projectsOf } from "./project-picker";
import { channelError } from "./shared";
import { asksProjects } from "./tracker-attach-dialog";

/** The same picker as the connect dialog, filled by checking the account that is already connected. */
function ProjectsDialog({ agentId, agentName, presence, onClose }: { agentId: string; agentName: string; presence: Presence; onClose: () => void }) {
  const saved = (presence.setup as { projects?: string[] } | null)?.projects ?? [];
  const [chosen, setChosen] = useState<string[]>(saved);
  const patch = usePatchPresence(agentId);
  const account = { integration_id: presence.integration_id, connection: { connection_id: presence.connection!.id } };
  const probe = useQuery({
    queryKey: ["presence-projects", presence.id] as const,
    queryFn: () => probePresence(agentId, account),
    retry: false,
    gcTime: 0,
  });
  return (
    <FormDialog
      open
      onOpenChange={(o) => !o && onClose()}
      title={`Projects of ${presence.handle ?? agentName}`}
      submitLabel="Save projects"
      size="md"
      busy={patch.isPending}
      submitDisabled={!probe.data}
      error={patch.error ?? probe.error}
      onSubmit={(e) => {
        e.preventDefault();
        patch.mutate({ id: presence.id, setup: { ...(presence.setup as Record<string, unknown> | null), projects: chosen } }, { onSuccess: onClose });
      }}
    >
      {probe.isPending ? (
        <Loading />
      ) : probe.data ? (
        <ProjectPicker
          agentName={agentName}
          list={projectsOf(probe.data)}
          search={async (text) => projectsOf(await probePresence(agentId, { ...account, choices_query: { projects: text } }))}
          formatError={channelError}
          value={chosen}
          onChange={setChosen}
        />
      ) : null}
    </FormDialog>
  );
}

/**
 * (P6-PING-4, `14 §14`) An agent's own tracker account: the account and server, its state in words, how its token
 * renews and how to tag it. Owners change the projects and replace a dead token (the account's Replace dialog, then the
 * agent re-attaches by itself); Disconnect stays available to members.
 */
export function TrackerPresenceRow({
  agentId,
  agentName,
  workspaceName,
  wsId,
  orgId,
  canOwn,
  presence,
  connector,
  manage,
}: {
  agentId: string;
  agentName: string;
  workspaceName: string;
  wsId?: string;
  orgId?: string;
  canOwn: boolean;
  presence: Presence;
  connector?: ConnectorInfo;
  /** (FIX-314) The setup controls show (Set up, or the gated line was opened). */
  manage: boolean;
}) {
  const qc = useQueryClient();
  const platform = connector?.display_name ?? presence.connector_id;
  const account = useConnection(presence.connection?.id);
  const reattach = useReattachPresence(agentId);
  const detach = useDetachPresence(agentId);
  const [editing, setEditing] = useState(false);
  const [replacing, setReplacing] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const paused = isPaused(presence);
  // A token that no longer works, or one Aurora doesn't use for what it may do: both are replaced.
  const dead = !paused && (presence.status_reason === "credential_dead" || presence.status_reason === "account_too_powerful");
  // The organization's shared account is reconnected by an organization admin; a workspace's own by its owners.
  const shared = presence.connection?.scope === "organization";
  const org = useOrg(shared && dead ? orgId : undefined);
  const orgAdmin = org.data?.my_role === "owner" || org.data?.my_role === "admin";
  const canReplace = dead && (shared ? orgAdmin : canOwn);
  const state = trackerStateText(presence);
  const listening = state === "Listening";
  const handle = presence.handle ?? presence.connection?.label ?? "";
  const error = reattach.error ?? detach.error;
  return (
    <li className="space-y-3 p-3 sm:px-4" data-testid="tracker-presence-row">
      <div className="space-y-1">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="font-medium text-ink">{platform}</span>
          <code className="break-all font-mono text-xs text-ink-2">{handle}</code>
          <span className="break-all text-sm text-ink-2">{presence.tenant_label}</span>
        </div>
        {paused ? (
          <PausedPresence orgId={orgId} label={presence.tenant_label} />
        ) : (
          <StatusLine tone={listening ? "ok" : dead || presence.status_reason === "connection_unavailable" ? "fail" : "idle"}>{state}</StatusLine>
        )}
        <RenewalLine token={account.data?.token} />
        {presence.status === "active" && !paused ?<p className="text-sm text-ink-2">{tagLine(handle, presence.tenant_label, agentName)}</p> : null}
        {dead && shared && org.data && !orgAdmin ? (
          <p className="text-sm text-ink-2">An admin of the organization replaces this token.</p>
        ) : null}
      </div>
      {manage ? (
        <div className="flex flex-wrap gap-2">
          {canReplace ? (
            <Button size="sm" disabled={!account.data || reattach.isPending} onClick={() => setReplacing(true)}>
              Replace token
            </Button>
          ) : null}
          {canOwn && !paused && asksProjects(connector?.presence_setup) ? (
            <Button size="sm" variant="outline" onClick={() => setEditing(true)}>
              Projects…
            </Button>
          ) : null}
          <Button size="sm" variant="outline" disabled={detach.isPending} onClick={() => setLeaving(true)}>
            Disconnect
          </Button>
        </div>
      ) : null}
      <ErrorNotice
        error={error}
        format={(e) => attachErrorText(e, { agent: agentName, workspace: workspaceName, platform, host: presence.tenant_label }) ?? channelError(e)}
      />
      {editing ? <ProjectsDialog agentId={agentId} agentName={agentName} presence={presence} onClose={() => setEditing(false)} /> : null}
      {replacing && account.data && orgId ? (
        <ConnectDialog
          appId={account.data.app_id}
          name={platform}
          workspaceId={wsId ?? ""}
          orgId={orgId}
          orgScope={presence.connection?.scope === "organization"}
          reconnect={account.data.id}
          onReconnected={() => {
            // The new token is stored: the agent takes it up by itself.
            reattach.mutate({ id: presence.id });
            void qc.invalidateQueries({ queryKey: accountKeys.all });
            void qc.invalidateQueries({ queryKey: ["connections"] });
          }}
          onClose={() => setReplacing(false)}
        />
      ) : null}
      <ConfirmDialog
        open={leaving}
        onOpenChange={setLeaving}
        title={`Disconnect ${agentName} from ${platform}?`}
        description="Tags stop reaching it. The account and its access stay under Apps & accounts."
        confirmLabel="Disconnect"
        danger
        busy={detach.isPending}
        onConfirm={() => detach.mutate(presence.id, { onSettled: () => setLeaving(false) })}
      />
    </li>
  );
}
