"use client";

import Link from "next/link";
import { useState } from "react";

import { DynamicForm } from "@/components/apps/dynamic-form";
import { AskAdminForm, nameList } from "@/components/ask-admin";
import { Altitude } from "@/components/ui/altitude";
import { MailIcon } from "@/components/ui/icons";
import { fmtDate } from "@/components/account/key-table";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Button, buttonVariants } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { inputClass } from "@/components/ui/field";
import { CheckboxField } from "@/components/ui/form";
import { Notice } from "@/components/ui/notice";
import { TrackerAttachDialog } from "./tracker-attach-dialog";
import { TrackerPresenceRow } from "./tracker-presence-row";
import { ItemList, Section } from "@/components/ui/section";
import { defaultValues, validateFields, visibleFields, type FieldValues } from "@/lib/api/apps";
import {
  useAttachPresence,
  useDecideReach,
  useDeleteSpaceBinding,
  useDetachPresence,
  usePatchSpaceBinding,
  usePresenceOptions,
  usePresences,
  useReach,
  useReattachPresence,
  useReplacePresenceToken,
  useSpaceBindings,
  type Listen,
  type Presence,
  type PresenceMode,
  type PresenceOption,
  type SpaceBinding,
} from "@/lib/api/channels";
import { attachErrorText, dedicatedWays, isTrackerConnector, isTrackerPresence, ownerOnlyText, pasteFields, type DedicatedWay } from "@/lib/channels";
import { useAltitude } from "@/lib/altitude";
import { answersInText, botText, ownAccountText } from "@/lib/chat-presence";
import { ErrorNotice } from "@/components/ui/notice";
import { ApiError } from "@/lib/api/client";
import { usePatchAgent } from "@/lib/api/agents";
import { dedicatedFields, fieldsOptional, formFields, useConnectors, type ConnectorInfo } from "@/lib/api/connectors";
import { useOrg, useWorkspace } from "@/lib/api/queries";
import { orgRoutes } from "@/lib/routes";
import { cn } from "@/lib/utils";

import { isTalkable, NextSteps } from "./agent-next-steps";
import { isPaused, PausedPresence } from "./presence-paused";
import { AgentWhereAgentsAnswer } from "./where-agents-answer-levels";
import { ClosedLine, useRuleLevelHref } from "./where-agents-answer-why";
import { personName } from "@/lib/workspace-name";
import { channelError, MutationError, StatusChip } from "./shared";

/** Empty state: the organization has no chat integration, so say who can create one. */
function NoIntegration({ orgId }: { orgId?: string }) {
  const org = useOrg(orgId);
  const admin = org.data?.my_role === "owner" || org.data?.my_role === "admin";
  return (
    <Notice tone="neutral" role="status" className="space-y-2" data-testid="no-integration">
      <p>
        This organization has no chat integration yet. An organization owner or admin connects one (for example Mattermost) under
        Chat platforms.
      </p>
      {admin && org.data ? (
        <Link href={orgRoutes(org.data.slug).chatPlatforms()} className={cn(buttonVariants({ variant: "outline", size: "sm" }))}>
          Connect a chat platform
        </Link>
      ) : null}
    </Notice>
  );
}

/**
 * (P6-PING-4) Connect the agent's own tracker account: for owners; members read why not. With `hideDenied` (FIX-314, the
 * bring-your-own agent's page) a member gets no button at all, only the reason.
 */
function TrackerAttachCard({
  agentId,
  agentName,
  workspaceName,
  option,
  hideDenied,
}: {
  agentId: string;
  agentName: string;
  workspaceName: string;
  option: PresenceOption;
  hideDenied: boolean;
}) {
  const [open, setOpen] = useState(false);
  const allowed = option.can_attach.includes("dedicated");
  return (
    <div className="space-y-3 rounded-card border border-line bg-surface p-4 shadow-card sm:p-5">
      <div>
        <h3 className="font-display text-base font-semibold text-ink">
          {option.connector_name} · {option.tenant_label}
        </h3>
        <p className="text-sm text-ink-2">
          {agentName} answers when someone tags its own {option.connector_name} account.
        </p>
      </div>
      {allowed || !hideDenied ? (
        <Button type="button" disabled={!allowed} onClick={() => setOpen(true)}>
          Connect {agentName}&apos;s {option.connector_name} account
        </Button>
      ) : null}
      {allowed ? null : <p className="text-sm text-ink-2">{ownerOnlyText(workspaceName, agentName, option.connector_name)}</p>}
      {open ? (
        <TrackerAttachDialog
          agentId={agentId}
          agentName={agentName}
          workspaceName={workspaceName}
          option={option}
          onClose={() => setOpen(false)}
        />
      ) : null}
    </div>
  );
}

function AttachForms({ agentId, orgId, agentName, workspaceName, hideDenied }: { agentId: string; orgId?: string; agentName: string; workspaceName: string; hideDenied: boolean }) {
  const options = usePresenceOptions(agentId);
  if (options.isPending) return <Loading />;
  if (options.isError) return <ErrorState error={options.error} onRetry={() => options.refetch()} />;
  if (options.data.items.length === 0) return <NoIntegration orgId={orgId} />;
  const usable = options.data.items.filter((o) => !o.attached);
  if (usable.length === 0) {
    return <p className="text-sm text-muted">No active integration is left to attach to.</p>;
  }
  const chat = usable.filter((o) => !o.connection);
  // With `hideDenied`, a platform this person can't attach to in any way is no choice: only its reason is said.
  const offered = hideDenied ? chat.filter((o) => o.can_attach.length > 0) : chat;
  return (
    <div className="space-y-4">
      {usable
        .filter((o) => o.connection)
        .map((o) => (
          <TrackerAttachCard key={o.integration_id} agentId={agentId} agentName={agentName} workspaceName={workspaceName} option={o} hideDenied={hideDenied} />
        ))}
      {chat
        .filter((o) => !offered.includes(o) && o.modes.includes("dedicated"))
        .map((o) => (
          <p key={o.integration_id} className="text-sm text-ink-2">
            {ownerOnlyText(workspaceName, agentName, o.connector_name)}
          </p>
        ))}
      {offered.length > 0 ? <AttachForm agentId={agentId} usable={offered} agentName={agentName} workspaceName={workspaceName} hideDenied={hideDenied} /> : null}
    </div>
  );
}

/** The attach form's "Identity": the two ways to an own bot (C-1233), or the shared one. */
type Identity = DedicatedWay | "shared";

const SERVICE_ACCOUNT_LABEL = "This is a service account, not a person's account";

const IDENTITY_LABEL: Record<Identity, string> = {
  create: "Its own bot: create one",
  paste: "Its own bot: use an existing bot",
  shared: "Shared bot",
};

function AttachForm({ agentId, usable, agentName, workspaceName, hideDenied }: { agentId: string; usable: PresenceOption[]; agentName: string; workspaceName: string; hideDenied: boolean }) {
  const attach = useAttachPresence(agentId);
  const [pickedIntegration, setIntegrationId] = useState("");
  const [pickedIdentity, setIdentity] = useState<Identity | "">("");
  const [values, setValues] = useState<FieldValues>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  // (D-542) Asked once the server said the token's account is not a bot; the answer is about that token only.
  const [askService, setAskService] = useState(false);
  const [service, setService] = useState(false);
  const forgetService = () => {
    setAskService(false);
    setService(false);
  };

  // One integration → preselected; a shared bot is the only mode with no fields, so it is preselected too.
  const integrationId = pickedIntegration || (usable.length === 1 ? usable[0]!.integration_id : "");
  const integration = usable.find((o) => o.integration_id === integrationId);
  const modes = integration?.modes ?? [];
  // (C-1182) The agent's own bot needs an owner: the choice stays visible, disabled, with the reason.
  const allowed = (m: PresenceMode) => integration?.can_attach.includes(m) ?? false;
  const ownerOnly = integration && modes.includes("dedicated") && !allowed("dedicated");
  // (FIX-314) With `hideDenied` the choice isn't offered at all; the reason stays.
  const shownModes = hideDenied ? modes.filter(allowed) : modes;
  const platform = integration?.connector_name ?? "";
  const identity: Identity | "" = pickedIdentity || (modes.length === 1 && modes[0] === "shared" ? "shared" : "");
  const mode: PresenceMode | "" = identity === "" || identity === "shared" ? identity : "dedicated";
  const dedicated = integration
    ? pasteFields(formFields((integration.presence_setup as { dedicated?: unknown }).dedicated), integration.connector_id, integration.tenant_label)
    : [];
  const identities: Identity[] = integration
    ? [
        ...(shownModes.includes("dedicated") ? dedicatedWays(integration, dedicated.length > 0) : []),
        ...(shownModes.includes("shared") ? (["shared"] as const) : []),
      ]
    : [];
  const fields = identity === "paste" ? dedicated : [];

  function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!integration || !mode) return;
    const errs = validateFields(fields, values);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    const sent: Record<string, string> = {};
    for (const f of visibleFields(fields, values)) if (values[f.name]) sent[f.name] = values[f.name];
    attach.mutate(
      {
        integration_id: integration.integration_id,
        mode,
        ...(fields.length ? { fields: sent } : {}),
        ...(identity === "paste" && askService && service ? { service_account: true } : {}),
      },
      {
        onError: (error) => {
          if (error instanceof ApiError && error.code === "attestation_required") setAskService(true);
        },
        onSuccess: () => {
          setIntegrationId("");
          setIdentity("");
          setValues({});
          forgetService();
          // The request held the bot's credentials: drop it.
          attach.reset();
        },
      },
    );
  }

  return (
    <form className="space-y-4 rounded-card border border-line bg-surface p-4 shadow-card sm:p-5" onSubmit={submit} aria-busy={attach.isPending}>
      <h3 className="font-display text-base font-semibold text-ink">
        {usable.length === 1 ? `Attach this agent to ${usable[0]!.connector_name}` : "Attach to a chat platform"}
      </h3>
      <div className="space-y-1.5">
        <label htmlFor="att-int" className="block text-sm font-medium text-ink">
          Integration
        </label>
        <select
          id="att-int"
          className={inputClass}
          value={integrationId}
          onChange={(e) => {
            setIntegrationId(e.target.value);
            setIdentity("");
            setValues({});
            forgetService();
          }}
        >
          <option value="">Select…</option>
          {usable.map((i) => (
            <option key={i.integration_id} value={i.integration_id}>
              {i.connector_name} · {i.tenant_label}
            </option>
          ))}
        </select>
      </div>
      {integration ? (
        modes.length === 0 ? (
          <p className="text-sm text-muted">This integration offers no way to attach an agent.</p>
        ) : (
          <div className="space-y-1.5">
            <label htmlFor="att-mode" className="block text-sm font-medium text-ink">
              Identity
            </label>
            <select
              id="att-mode"
              className={inputClass}
              value={identity}
              onChange={(e) => {
                setIdentity(e.target.value as Identity);
                setValues(defaultValues(dedicated));
                forgetService();
              }}
            >
              <option value="">Select…</option>
              {identities.map((i) => (
                <option key={i} value={i} disabled={i !== "shared" && !allowed("dedicated")}>
                  {IDENTITY_LABEL[i]}
                </option>
              ))}
            </select>
            {ownerOnly ? <p className="text-sm text-ink-2">{ownerOnlyText(workspaceName, agentName, platform)}</p> : null}
          </div>
        )
      ) : null}
      {fields.length ? (
        <DynamicForm
          fields={fields}
          values={values}
          errors={errors}
          onChange={(n, v) => {
            setValues((p) => ({ ...p, [n]: v }));
            forgetService();
          }}
        />
      ) : null}
      {askService && identity === "paste" ? (
        <CheckboxField
          id="att-service-account"
          label={SERVICE_ACCOUNT_LABEL}
          checked={service}
          onChange={setService}
        />
      ) : null}
      <ErrorNotice
        error={attach.error}
        format={(e) => attachErrorText(e, { agent: agentName, workspace: workspaceName, platform, host: integration?.tenant_label ?? "" }) ?? channelError(e)}
      />
      <Button type="submit" disabled={!integration || !mode || !allowed(mode) || attach.isPending}>
        {attach.isPending ? "Attaching…" : "Attach"}
      </Button>
    </form>
  );
}

function PresenceRow({
  agentId,
  agentName,
  workspaceName,
  canOwn,
  p,
  connector,
  orgId,
  manage,
  hideDenied,
}: {
  agentId: string;
  agentName: string;
  workspaceName: string;
  canOwn: boolean;
  p: Presence;
  connector?: ConnectorInfo;
  orgId?: string;
  /** (FIX-314) The setup controls show (Set up, or the gated line was opened); the row itself shows at every level. */
  manage: boolean;
  /** (FIX-314) A control this person's rights don't allow is left out, not shown disabled. */
  hideDenied: boolean;
}) {
  const platform = connector?.display_name ?? p.connector_id;
  const paused = isPaused(p);
  // (C-1182) Re-attaching the agent's own bot is for owners, like attaching it; detaching stays open to members.
  const ownerOnly = p.mode === "dedicated" && !canOwn;
  const reattach = useReattachPresence(agentId);
  const detach = useDetachPresence(agentId);
  const replace = useReplacePresenceToken(agentId);
  // (C-1233) An account somebody pasted: its token can be replaced. A server that doesn't say: not one.
  const pasted = p.mode === "dedicated" && p.origin === "pasted";
  const tokenFields = connector && p.mode === "dedicated" ? pasteFields(dedicatedFields(connector), p.connector_id, p.tenant_label) : [];
  // Re-attaching a bot Aurora creates takes no fields, where the platform can do without them.
  const reattachFields = pasted || !(connector && fieldsOptional(connector)) ? tokenFields : [];
  const [open, setOpen] = useState<"reattach" | "replace" | null>(null);
  const [detaching, setDetaching] = useState(false);
  const [values, setValues] = useState<FieldValues>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const fields = open === "replace" ? tokenFields : open === "reattach" ? reattachFields : [];
  // (D-542) As on the attach form: asked once the server said the account is not a bot.
  const [askService, setAskService] = useState(false);
  const [service, setService] = useState(false);
  const forgetService = () => {
    setAskService(false);
    setService(false);
  };
  function show(which: "reattach" | "replace") {
    setOpen((v) => (v === which ? null : which));
    forgetService();
    setValues({});
    setErrors({});
    reattach.reset();
    replace.reset();
  }
  function done() {
    setOpen(null);
    forgetService();
    // The form and the request held the token: drop both.
    setValues({});
    reattach.reset();
    replace.reset();
  }
  return (
    <li className="space-y-3 p-3 sm:px-4">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="font-medium text-ink">{connector?.display_name ?? p.connector_id}</span>
        <span className="min-w-0 break-all text-sm text-ink-2">{p.tenant_label}</span>
        {/* A tracker's "bot" is an account. The connector says so: an administrator without own access gets a presence with no connection. */}
        <span className="min-w-0 break-all text-sm text-ink-2">
          {pasted ? ownAccountText(p) : botText(p.mode, p.handle, isTrackerConnector(connector))}
        </span>
        {paused ? null : <StatusChip status={p.status} />}
      </div>
      {paused ? <PausedPresence orgId={orgId} label={p.tenant_label} /> : null}
      {p.status_reason && !paused ? (
        <Notice tone="pending" role="status">
          {p.status_reason}
        </Notice>
      ) : null}
      {manage ? (
        <div className="flex flex-wrap gap-2">
          {paused || (hideDenied && ownerOnly) ? null : (
            <Button
              variant="outline"
              size="sm"
              disabled={reattach.isPending || ownerOnly}
              onClick={() => (reattachFields.length ? show("reattach") : reattach.mutate({ id: p.id }))}
            >
              Re-attach
            </Button>
          )}
          {!pasted || !tokenFields.length || paused || (hideDenied && ownerOnly) ? null : (
            <Button variant="outline" size="sm" disabled={replace.isPending || ownerOnly} onClick={() => show("replace")}>
              Replace token…
            </Button>
          )}
          <Button variant="outline" size="sm" disabled={detach.isPending} onClick={() => setDetaching(true)}>
            Detach
          </Button>
        </div>
      ) : null}
      {manage && ownerOnly && !paused ? <p className="text-sm text-ink-2">{ownerOnlyText(workspaceName, agentName, platform)}</p> : null}
      <ConfirmDialog
        open={detaching}
        onOpenChange={setDetaching}
        title="Detach this agent from the chat platform?"
        description={`The agent stops answering in ${p.tenant_label} (${p.mode} identity). Conversations stay; you can attach it again later.`}
        confirmLabel="Detach"
        danger
        busy={detach.isPending}
        onConfirm={() => detach.mutate(p.id, { onSettled: () => setDetaching(false) })}
      />
      {open && fields.length ? (
        <form
          className="space-y-4 rounded-card border border-line bg-subtle p-3 sm:p-4"
          onSubmit={(e) => {
            e.preventDefault();
            const errs = validateFields(fields, values);
            setErrors(errs);
            if (Object.keys(errs).length) return;
            const sent: Record<string, string> = {};
            for (const f of visibleFields(fields, values)) if (values[f.name]) sent[f.name] = values[f.name];
            (open === "replace" ? replace : reattach).mutate(
              { id: p.id, fields: sent, ...(askService && service ? { service_account: true } : {}) },
              {
                onSuccess: done,
                onError: (error) => {
                  if (error instanceof ApiError && error.code === "attestation_required") setAskService(true);
                },
              },
            );
          }}
        >
          <DynamicForm
            fields={fields}
            values={values}
            errors={errors}
            onChange={(n, v) => {
              setValues((s) => ({ ...s, [n]: v }));
              forgetService();
            }}
          />
          {askService ? (
            <CheckboxField id={`service-account-${p.id}`} label={SERVICE_ACCOUNT_LABEL} checked={service} onChange={setService} />
          ) : null}
          <Button type="submit" size="sm" disabled={reattach.isPending || replace.isPending}>
            {open === "replace" ? "Replace token" : "Re-attach with these values"}
          </Button>
        </form>
      ) : null}
      <ErrorNotice
        error={replace.error ?? reattach.error ?? detach.error}
        format={(e) => attachErrorText(e, { agent: agentName, workspace: workspaceName, platform, host: p.tenant_label }) ?? channelError(e)}
      />
    </li>
  );
}

function Presences({ agentId, orgId, canOwn, agentName, wsId, manage, hideDenied }: { agentId: string; orgId?: string; canOwn: boolean; agentName: string; wsId?: string; manage: boolean; hideDenied: boolean }) {
  const q = usePresences(agentId);
  const workspaceName = useWorkspace(wsId).data?.name ?? "this workspace";
  const connectors = useConnectors();
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  const byId = new Map((connectors.data?.items ?? []).map((c) => [c.id, c]));
  return (
    <Section id="presences" title="Presences" description="Where this agent is present on chat platforms.">
      {q.data.items.length === 0 ? (
        <EmptyState title="Not attached anywhere">{manage ? "Attach this agent to a chat platform below." : undefined}</EmptyState>
      ) : (
        <ItemList aria-label="Presence list">
          {q.data.items.map((p) =>
            isTrackerPresence(p) ? (
              <TrackerPresenceRow
                key={p.id}
                agentId={agentId}
                agentName={agentName}
                workspaceName={workspaceName}
                wsId={wsId}
                orgId={orgId}
                canOwn={canOwn}
                presence={p}
                connector={byId.get(p.connector_id)}
                manage={manage}
              />
            ) : (
              <PresenceRow
                key={p.id}
                manage={manage}
                hideDenied={hideDenied}
                agentId={agentId}
                agentName={agentName}
                workspaceName={workspaceName}
                canOwn={canOwn}
                p={p}
                connector={byId.get(p.connector_id)}
                orgId={orgId}
              />
            ),
          )}
        </ItemList>
      )}
    </Section>
  );
}

/** The setup of the chats: what comes after attaching (owners) and attaching another one. */
function PresenceSetup({ agentId, orgId, canOwn, agentName, wsId, hideDenied }: { agentId: string; orgId?: string; canOwn: boolean; agentName: string; wsId?: string; hideDenied: boolean }) {
  const q = usePresences(agentId);
  const workspaceName = useWorkspace(wsId).data?.name ?? "this workspace";
  // The list above says why when the read fails.
  if (!q.data) return null;
  return (
    <>
      {canOwn
        ? q.data.items
            .filter((p) => isTalkable(p) && !isTrackerPresence(p) && !isPaused(p))
            .map((p) => <NextSteps key={p.id} agentId={agentId} agentName={agentName} orgId={orgId} presence={p} />)
        : null}
      <AttachForms agentId={agentId} orgId={orgId} agentName={agentName} workspaceName={workspaceName} hideDenied={hideDenied} />
    </>
  );
}

const LISTEN: Listen[] = ["mentions", "all"];

/** `manage` shows each channel's controls; without it the list is the names, to read. */
function Bindings({ agentId, agentName, orgId, wsId, manage }: { agentId: string; agentName: string; orgId?: string; wsId?: string; manage: boolean }) {
  const q = useSpaceBindings(agentId);
  const levelHref = useRuleLevelHref(orgId, wsId);
  const patch = usePatchSpaceBinding(agentId);
  const del = useDeleteSpaceBinding(agentId);
  const [removing, setRemoving] = useState<SpaceBinding | null>(null);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  return (
    <Section id="space-bindings" title="Space bindings" description="Chat spaces this agent listens in.">
      {q.data.items.length === 0 ? (
        <p className="text-sm text-muted">No spaces are bound to this agent.</p>
      ) : (
        <ItemList aria-label="Space binding list">
          {q.data.items.map((b) => (
            <li key={b.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 p-3 text-sm sm:px-4">
              <span className="min-w-0 break-all font-medium text-ink">{b.space_label}</span>
              {manage ? (
                <>
                  <label className="flex items-center gap-2 text-ink-2">
                    Listen
                    <select
                      aria-label={`Listen mode for ${b.space_label}`}
                      className={inputClass + " w-auto"}
                      value={b.listen}
                      disabled={patch.isPending}
                      onChange={(e) => patch.mutate({ id: b.id, body: { listen: e.target.value as Listen } })}
                    >
                      {LISTEN.map((l) => (
                        <option key={l} value={l}>
                          {l}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="flex items-center gap-2 text-ink-2">
                    <input
                      type="checkbox"
                      className="size-4 shrink-0 accent-accent"
                      checked={b.followups_need_mention}
                      disabled={patch.isPending}
                      onChange={(e) => patch.mutate({ id: b.id, body: { followups_need_mention: e.target.checked } })}
                    />
                    Follow-ups need a mention
                  </label>
                  <Button
                    variant="outline"
                    size="sm"
                    className="sm:ml-auto"
                    aria-label={`Remove binding ${b.space_label}`}
                    disabled={del.isPending}
                    onClick={() => setRemoving(b)}
                  >
                    Remove
                  </Button>
                </>
              ) : null}
              {/* (P6-CHL-3) Why the agent is silent here: said at every view level, like the name. */}
              {b.closed ? (
                <ClosedLine id={`closed-${b.id}`} closed={b.closed} space={b.space_label} agentName={agentName} href={levelHref(b.closed.level)} />
              ) : null}
            </li>
          ))}
        </ItemList>
      )}
      <ConfirmDialog
        open={!!removing}
        onOpenChange={(o) => {
          if (!o) setRemoving(null);
        }}
        title="Remove this space binding?"
        description={`The agent stops listening in ${removing?.space_label ?? "this space"}. Someone who owns the agent can bind it again.`}
        confirmLabel="Remove binding"
        danger
        busy={del.isPending}
        onConfirm={() => {
          if (removing) del.mutate(removing.id, { onSettled: () => setRemoving(null) });
        }}
      />
      <MutationError error={patch.error ?? del.error} />
    </Section>
  );
}

function Reach({ agentId, canOwn }: { agentId: string; canOwn: boolean }) {
  const q = useReach(agentId);
  const decide = useDecideReach(agentId);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  const pending = q.data.items.filter((g) => g.state === "pending");
  const history = q.data.items.filter((g) => g.state !== "pending");
  return (
    <Section id="reach-requests" title="Reach requests" description="People who asked to reach this agent from a chat platform.">
      {pending.length === 0 ? (
        <p className="text-sm text-muted">No pending requests.</p>
      ) : (
        <ItemList aria-label="Pending reach requests">
          {pending.map((g) => (
            <li key={g.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 p-3 text-sm sm:px-4">
              <span className="font-medium text-ink">{g.subject_label}</span>
              <span className="text-xs text-muted">{g.subject_kind}</span>
              <span className="text-xs text-muted">Requested {fmtDate(g.created_at)}</span>
              {canOwn ? (
                <span className="flex gap-2 sm:ml-auto">
                  <Button
                    variant="approve"
                    size="sm"
                    aria-label={`Approve ${g.subject_label}`}
                    disabled={decide.isPending}
                    onClick={() => decide.mutate({ id: g.id, body: { decision: "approve", listen: g.listen, revision: g.revision } })}
                  >
                    Approve
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    aria-label={`Block ${g.subject_label}`}
                    disabled={decide.isPending}
                    onClick={() => decide.mutate({ id: g.id, body: { decision: "block", revision: g.revision } })}
                  >
                    Block
                  </Button>
                </span>
              ) : null}
            </li>
          ))}
        </ItemList>
      )}
      <MutationError error={decide.error} />
      {history.length ? (
        <details className="space-y-2">
          <summary className="cursor-pointer text-sm font-medium text-ink">History ({history.length})</summary>
          <ItemList aria-label="Reach history" className="mt-2 text-sm">
            {history.map((g) => (
              <li key={g.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 p-3 sm:px-4">
                <span className="text-ink">{g.subject_label}</span>
                <StatusChip status={g.state} />
                <span className="text-xs text-muted">
                  {g.decided_by ? `${personName(g.decided_by.display_name)} · ` : ""}
                  {fmtDate(g.decided_at ?? g.created_at)}
                </span>
              </li>
            ))}
          </ItemList>
        </details>
      ) : null}
    </Section>
  );
}

/** (phase 5, P4-NARR, C-852) "Show progress in chat": the agent's `narration_cards` setting. Off by default. */
function NarrationSwitch({ wsId, agentId, value, canOwn }: { wsId?: string; agentId: string; value: boolean; canOwn: boolean }) {
  const patch = usePatchAgent(wsId, agentId);
  return (
    <Section id="narration" title="Progress in chat" description="How this agent shows its work on chat platforms.">
      <CheckboxField
        id="narration-cards"
        label="Show progress in chat"
        hint="Posts one message per reply that lists the steps the agent takes, updated as they run and shrunk to one line when the answer arrives. Chat platforms that can edit messages only. In shared channels the card shows step names, not details."
        checked={value}
        disabled={!canOwn || patch.isPending}
        onChange={(checked) => patch.mutate({ narration_cards: checked })}
      />
      <MutationError error={patch.error} />
    </Section>
  );
}

/**
 * (P5-REFINE-14, channels-3, D-417) The Chats empty state: "<Agent> isn't in any chat yet", who can connect a platform, and
 * **Ask an admin** to connect the platforms the instance has connectors for, with an optional reason. The request goes to
 * every admin who can do it; no one's name is in the control.
 */
export function NoChatYet({ agentName, wsId }: { agentName?: string; wsId?: string }) {
  const name = agentName ?? "This agent";
  const connectors = useConnectors();
  const platforms = nameList((connectors.data?.items ?? []).map((c) => c.display_name));
  return (
    <EmptyState title={`${name} isn't in any chat yet`} icon={<MailIcon />} when="Only organization owners and admins can connect a chat platform." action={<AskAdminForm workspaceId={wsId} subject="chat_platform" platforms={platforms || undefined} placeholder={`So ${name} can answer in #ops`} />} />
  );
}

/**
 * (FIX-314, D-537, D-538, C-1229) Which channels the agent answers in. The **names** are for the workspace's owners in
 * their own right (`canOwn`): a name can be a private channel the reader is not in. Everyone else, an organization's
 * owners and admins included, reads how many there are. The names show at every level; their controls are Expert.
 */
function ChannelNames({ agentId, agentName, orgId, wsId, canOwn }: { agentId: string; agentName: string; orgId?: string; wsId?: string; canOwn: boolean }) {
  const presences = usePresences(agentId);
  const alt = useAltitude();
  const [opened, setOpened] = useState(false);
  const shared = (presences.data?.items ?? []).filter((p) => p.mode === "shared");
  const count = shared.reduce((n, p) => n + p.bindings.count, 0);
  if (canOwn) {
    return (
      <div className="space-y-3">
        <Bindings agentId={agentId} agentName={agentName} orgId={orgId} wsId={wsId} manage={alt.allows("expert") || opened} />
        {count > 0 ? (
          <Altitude id="chat.bindings" level="expert" label="Listening, follow-ups and removing channels" onOpen={() => setOpened(true)}>
            {null}
          </Altitude>
        ) : null}
      </div>
    );
  }
  if (shared.length === 0) return null;
  return <p className="text-sm text-ink-2">{answersInText(count)}</p>;
}

/**
 * Presences, space bindings, reach requests and progress in chat: the Chats group of the Automations page. The presences
 * show at every view level; what sets them up is behind one line (FIX-314). A bring-your-own agent (`byo`) has the
 * presences and the channels, without reach requests or progress in chat, and leaves out every control the viewer's
 * rights don't allow: all of them without `canUse` (an administrator who is not one of the workspace's people).
 */
export function ChannelsBody({ agentId, agentName = "this agent", orgId, canOwn, canUse = true, wsId, narrationCards = false, byo = false }: { agentId: string; agentName?: string; orgId?: string; canOwn: boolean; canUse?: boolean; wsId?: string; narrationCards?: boolean; byo?: boolean }) {
  const alt = useAltitude();
  const [setupOpened, setSetupOpened] = useState(false);
  const manage = canUse && (alt.allows("setup") || setupOpened);
  return (
    <div className="space-y-8">
      <Presences agentId={agentId} agentName={agentName} orgId={orgId} canOwn={canOwn} wsId={wsId} manage={manage} hideDenied={byo} />
      {/* Not even the line that would open them for someone who may use none. */}
      {canUse ? (
        <Altitude id="chat.setup" level="setup" label={byo ? "Attach and detach chats" : "Attach, detach and progress in chat"} onOpen={() => setSetupOpened(true)}>
          <PresenceSetup agentId={agentId} agentName={agentName} orgId={orgId} canOwn={canOwn} wsId={wsId} hideDenied={byo} />
          {byo ? null : <NarrationSwitch wsId={wsId} agentId={agentId} value={narrationCards} canOwn={canOwn} />}
        </Altitude>
      ) : null}
      {/* (P5-REFINE-3, P5-REFINE-14) The channels' controls and the reach requests are Expert. */}
      <ChannelNames agentId={agentId} agentName={agentName} orgId={orgId} wsId={wsId} canOwn={canOwn} />
      {/* (P6-CHL-3, D-536) The agent's own member limit and channel lists: its workspace's owners in their own right. */}
      {canOwn && canUse && wsId ? (
        <Altitude id="chat.rules" level="setup" label="Member limit and channel lists">
          <AgentWhereAgentsAnswer agentId={agentId} agentName={agentName} wsId={wsId} />
        </Altitude>
      ) : null}
      {byo ? null : (
        <Altitude id="chat.reach" level="expert">
          <Reach agentId={agentId} canOwn={canOwn} />
        </Altitude>
      )}
    </div>
  );
}

/**
 * (FIX-314, D-537) A bring-your-own agent has no Automations page: its chats are on its Connect page. Nothing when it is
 * in no chat and the organization has no chat platform to attach it to.
 */
export function ByoChats(props: { agentId: string; agentName: string; orgId?: string; canOwn: boolean; canUse: boolean; wsId?: string }) {
  // The attach choices are for the workspace's people: nobody else asks for them.
  const options = usePresenceOptions(props.agentId, props.canUse);
  const presences = usePresences(props.agentId);
  if (presences.isPending) return <Loading />;
  if (presences.data && presences.data.items.length === 0 && (options.data?.items.length ?? 0) === 0) return null;
  return (
    <div id="chats" className="space-y-3">
      <h3 className="font-display text-base font-semibold text-ink">Chats</h3>
      <ChannelsBody {...props} byo />
    </div>
  );
}

export function AgentChannelsTab({
  agentId,
  agentName,
  orgId,
  canOwn,
  wsId,
  narrationCards = false,
}: {
  agentId: string;
  agentName?: string;
  orgId?: string;
  canOwn: boolean;
  wsId?: string;
  narrationCards?: boolean;
}) {
  // The organization's integrations this agent can be attached to (attached ones included): `GET /v1/connectors` lists
  // the connector types installed on the instance, not what the organization has connected.
  const options = usePresenceOptions(agentId);
  const presences = usePresences(agentId);
  // (P5-POLISH-6, C6) The organization has no chat integration and the agent is attached nowhere: the whole tab is one
  // empty state. Presences, Space bindings, Reach requests and Show progress in chat appear only when there is one.
  if (options.data && options.data.items.length === 0 && presences.data && presences.data.items.length === 0) {
    return <NoChatYet agentName={agentName} wsId={wsId} />;
  }
  return <ChannelsBody agentId={agentId} agentName={agentName} orgId={orgId} canOwn={canOwn} wsId={wsId} narrationCards={narrationCards} />;
}
