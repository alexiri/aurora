"use client";

/**
 * (P6-CHL-3, `14 §16`) "Where agents answer" at each of the four levels. Each reads and writes only through its own
 * level's routes, and is rendered only for a viewer the server lets edit that level: a level above is named from what
 * the viewer's own reads say, never from a read meant for a higher role.
 */
import { useState } from "react";

import { ConfirmDetails, needsConfirmation, savedValues } from "@/components/admin/settings/settings-section-form";
import { ErrorState, Loading } from "@/components/states";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Section } from "@/components/ui/section";
import { useAgentChannelLimit, useSaveChannelLimit, useWorkspaceRulePlatforms, type RuleScope } from "@/lib/api/channel-rules";
import { useIntegrations, usePresences, type AdminChannelIntegration } from "@/lib/api/channels";
import { ApiError } from "@/lib/api/client";
import { useConnectors, type ConnectorInfo } from "@/lib/api/connectors";
import { errorMessage, fieldErrors } from "@/lib/api/errors";
import { useOrg, useWorkspace, type Workspace } from "@/lib/api/queries";
import { useSettingsSaver, useSettingsSection, type SettingsPreview, type SettingsSection } from "@/lib/api/settings";
import { isTrackerConnector } from "@/lib/channels";
import { CARD_TITLE, INSTANCE_HINT, limitErrorText, limitHint, type Limit } from "@/lib/channel-rules";

import { ChannelLists, LimitField, LockedLimit, WhereAgentsAnswer, type PlatformsRead, type RulePlatform } from "./where-agents-answer";
import { AgentEffectiveRules } from "./where-agents-answer-why";

const LIMIT_KEY = "channels.max_members";

/** The instance's limit: one setting (section `channels`) for every platform, saved like any instance setting. */
function InstanceLimit() {
  const q = useSettingsSection("channels");
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  return <InstanceLimitForm section={q.data} onReload={() => void q.refetch()} />;
}

function InstanceLimitForm({ section, onReload }: { section: SettingsSection; onReload: () => void }) {
  const saver = useSettingsSaver();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [asking, setAsking] = useState<{ preview: SettingsPreview; send: () => void } | null>(null);
  // A section without the setting shows no field: nothing on the page depends on it.
  const setting = section.settings?.find((s) => s.key === LIMIT_KEY);
  if (!setting) return null;
  const effective = Number(setting.value as unknown);
  // `id` is the setting's key, so a link from All settings or Set in Helm lands on it.
  if (setting.locked) {
    return (
      <div id={LIMIT_KEY} className="scroll-mt-24">
        <LockedLimit value={effective} settingKey={LIMIT_KEY} helmKey={setting.helm_key} hint={INSTANCE_HINT} />
      </div>
    );
  }

  async function save(value: number | null, done: () => void) {
    const values = savedValues(section);
    if (value === null) delete values[LIMIT_KEY];
    else values[LIMIT_KEY] = value;
    const body = { generation: section.generation, values };
    const put = async () => {
      setBusy(true);
      try {
        await saver.put("channels", body);
        setError(null);
        done();
      } catch (e) {
        setError(e);
        if (e instanceof ApiError && (e.code === "stale_revision" || e.code === "setting_locked")) onReload();
      } finally {
        setBusy(false);
        setAsking(null);
      }
    };
    setBusy(true);
    setError(null);
    try {
      const preview = await saver.preview("channels", body);
      // A higher limit lets agents answer in more channels: the server flags it, and it is confirmed.
      if (needsConfirmation(preview)) setAsking({ preview, send: () => void put() });
      else await put();
    } catch (e) {
      setError(e);
      if (e instanceof ApiError && e.code === "stale_revision") onReload();
    } finally {
      setBusy(false);
    }
  }

  const refused = Object.entries(fieldErrors(error)).find(([path]) => path.endsWith("max_members"))?.[1];
  const stale = error instanceof ApiError && error.code === "stale_revision";
  return (
    <div id={LIMIT_KEY} className="scroll-mt-24">
      <LimitField
        id="channel-limit-instance"
        stored={setting.source === "dashboard" ? effective : null}
        placeholder={String(setting.default as unknown)}
        hint={INSTANCE_HINT}
        saving={busy}
        error={error}
        errorText={stale ? "Someone changed this meanwhile. The latest value is loaded; save again." : refused}
        onSave={(v, done) => void save(v, done)}
        onEdit={() => setError(null)}
      />
      <ConfirmDialog
        open={asking !== null}
        onOpenChange={(o) => {
          if (!o) setAsking(null);
        }}
        title={asking?.preview.loosening.length ? "Allow more than before?" : "Save this setting?"}
        description="This changes where agents may answer."
        confirmLabel="Yes, save"
        cancelLabel="Go back"
        busy={busy}
        onConfirm={() => asking?.send()}
      >
        {asking ? <ConfirmDetails preview={asking.preview} fields={section.fields} title={CARD_TITLE} /> : null}
      </ConfirmDialog>
    </div>
  );
}

/** Administration › Chat platforms: the limit alone (the lists are on each connection's page). */
export function InstanceLimitCard() {
  return (
    <div data-testid="where-agents-answer">
      <Section id="where-agents-answer" title={CARD_TITLE} description="Channel lists are on the page of each platform connected for organizations." card>
        <InstanceLimit />
      </Section>
    </div>
  );
}

/** What the instance's lists of one connection are drawn from, wherever they are shown. */
function instanceLists(row: AdminChannelIntegration, connector: ConnectorInfo | undefined) {
  return {
    scope: { level: "instance", integrationId: row.id } as const,
    platforms: {
      state: "ready",
      items: [
        { id: row.id, name: connector?.display_name ?? row.connector_id, tenantLabel: row.tenant_label, canAdd: row.status === "active", tracker: isTrackerConnector(connector) },
      ],
    } satisfies PlatformsRead,
    noPlatforms: "Channels can be listed once this platform is connected and working.",
  };
}

/** One connection of the instance admins: its lists, and the instance's limit (not for an issue tracker, which has none). */
export function InstanceWhereAgentsAnswer({ row, connector }: { row: AdminChannelIntegration; connector: ConnectorInfo | undefined }) {
  return <WhereAgentsAnswer limit={isTrackerConnector(connector) ? undefined : <InstanceLimit />} {...instanceLists(row, connector)} />;
}

/**
 * (FIX-317) The instance's lists of an organization's own connection (instance admins). No limit field: the instance has
 * one limit for every connection, on Chat platforms.
 */
export function InstanceChannelLists({ row, connector }: { row: AdminChannelIntegration; connector: ConnectorInfo | undefined }) {
  return <ChannelLists {...instanceLists(row, connector)} />;
}

/** A level's own limit below the instance, with the limit in force above it in the hint. */
function LevelLimit({
  scope,
  stored,
  ceiling,
  unknownCeiling,
  inherit,
}: {
  scope: Exclude<RuleScope, { level: "instance" }>;
  stored: number | null;
  ceiling: Limit | null;
  /** The sentence while the limit above isn't known to this viewer. */
  unknownCeiling?: string;
  /** The empty field's placeholder while that limit isn't known. */
  inherit: string;
}) {
  const save = useSaveChannelLimit(scope);
  const code = save.error instanceof ApiError ? save.error.code : null;
  return (
    <LimitField
      id={`channel-limit-${scope.level}`}
      stored={stored}
      placeholder={ceiling ? String(ceiling.value) : inherit}
      hint={limitHint(ceiling, unknownCeiling)}
      saving={save.isPending}
      error={save.error}
      errorText={limitErrorText(save.error) ?? (code === "invalid_request" ? errorMessage(save.error) : undefined)}
      onSave={(v, done) => save.mutate(v, { onSuccess: done })}
      onEdit={() => save.reset()}
    />
  );
}

/** Organization › Chat platforms (owners and admins). */
export function OrgWhereAgentsAnswer({ orgId }: { orgId: string }) {
  const org = useOrg(orgId);
  const integrations = useIntegrations(orgId);
  const connectors = useConnectors();
  const effective = org.data?.effective_channel_max_members;
  // The instance's own value is read by instance admins only: it is known here while it is the limit in force.
  const ceiling = effective?.level === "instance" ? effective : null;

  let platforms: PlatformsRead;
  if (integrations.isError) platforms = { state: "error", error: integrations.error, retry: () => void integrations.refetch() };
  else if (!integrations.data || connectors.isPending) platforms = { state: "pending" };
  else {
    platforms = {
      state: "ready",
      items: (integrations.data.items ?? []).map((i) => {
        const connector = connectors.data?.items.find((c) => c.id === i.connector_id);
        return {
          id: i.id,
          name: connector?.display_name ?? i.connector_id,
          tenantLabel: i.tenant_label,
          canAdd: i.status === "active" && !(i.scope === "instance" && i.in_use === false),
          tracker: isTrackerConnector(connector),
        };
      }),
    };
  }

  return (
    <WhereAgentsAnswer
      scope={{ level: "org", orgId }}
      limit={
        org.isError ? (
          <ErrorState error={org.error} onRetry={() => void org.refetch()} />
        ) : org.data ? (
          <LevelLimit
            scope={{ level: "org", orgId }}
            stored={org.data.settings?.channel_max_members ?? null}
            ceiling={ceiling}
            unknownCeiling="It can be at most the instance's limit."
            inherit="Same as the instance"
          />
        ) : (
          <Loading />
        )
      }
      platforms={platforms}
      noPlatforms="Connect a chat platform to list its channels here."
    />
  );
}

/**
 * Workspace › Settings › General (owners). Only the organization's owners and admins read its list of platforms, so a
 * workspace's platforms come from its own read (C-1232): the active connections serving its organization, for its
 * owners, with or without an agent.
 */
export function WorkspaceWhereAgentsAnswer({ workspace }: { workspace: Workspace }) {
  const fresh = useWorkspace(workspace.id);
  const org = useOrg(workspace.org_id);
  const serving = useWorkspaceRulePlatforms(workspace.id);
  const connectors = useConnectors();

  let platforms: PlatformsRead;
  if (serving.isError) platforms = { state: "error", error: serving.error, retry: () => void serving.refetch() };
  else if (!serving.data || connectors.isPending) platforms = { state: "pending" };
  else {
    platforms = {
      state: "ready",
      items: (serving.data.items ?? []).map((p) => {
        const connector = connectors.data?.items.find((c) => c.id === p.connector_id);
        const name = p.platform_label || connector?.display_name || p.connector_id;
        // Every connection the read gives is active and serves the organization.
        return { id: p.integration_id, name, tenantLabel: p.tenant_label || name, canAdd: true, tracker: isTrackerConnector(connector) };
      }),
    };
  }

  return (
    <WhereAgentsAnswer
      scope={{ level: "workspace", wsId: workspace.id }}
      limit={
        fresh.isError ? (
          <ErrorState error={fresh.error} onRetry={() => void fresh.refetch()} />
        ) : fresh.data ? (
          <LevelLimit
            scope={{ level: "workspace", wsId: workspace.id }}
            stored={fresh.data.channel_max_members ?? null}
            ceiling={org.data?.effective_channel_max_members ?? null}
            inherit="Same as your organization"
          />
        ) : (
          <Loading />
        )
      }
      platforms={platforms}
      noPlatforms="No chat platform serves your organization."
    />
  );
}

/** The agent's chats: its own limit and lists, and the rule in force for it (own-right owners of its workspace). */
export function AgentWhereAgentsAnswer({ agentId, agentName, wsId }: { agentId: string; agentName: string; wsId: string }) {
  const own = useAgentChannelLimit(agentId);
  const workspace = useWorkspace(wsId);
  const presences = usePresences(agentId);
  const connectors = useConnectors();

  let platforms: PlatformsRead;
  let items: RulePlatform[] = [];
  if (presences.isError) platforms = { state: "error", error: presences.error, retry: () => void presences.refetch() };
  else if (!presences.data || connectors.isPending) platforms = { state: "pending" };
  else {
    items = (presences.data.items ?? []).map((p) => {
      const connector = connectors.data?.items.find((c) => c.id === p.connector_id);
      return {
        id: p.integration_id,
        name: connector?.display_name ?? p.connector_id,
        tenantLabel: p.tenant_label,
        canAdd: p.served !== false,
        tracker: !!p.connection || isTrackerConnector(connector),
      };
    });
    platforms = { state: "ready", items };
  }
  // An agent that is only on issue trackers has no member limit to set.
  const onlyTrackers = items.length > 0 && items.every((p) => p.tracker);

  return (
    <div className="space-y-3">
      <WhereAgentsAnswer
        scope={{ level: "agent", agentId }}
        limit={
          onlyTrackers ? undefined : own.isError ? (
            <ErrorState error={own.error} onRetry={() => void own.refetch()} />
          ) : own.data ? (
            <LevelLimit
              scope={{ level: "agent", agentId }}
              stored={own.data.channel_max_members ?? null}
              ceiling={workspace.data?.effective_channel_max_members ?? null}
              inherit="Same as your workspace"
            />
          ) : (
            <Loading />
          )
        }
        platforms={platforms}
        noPlatforms={`${agentName} isn't on a chat platform yet.`}
      />
      {items.length > 0 ? <AgentEffectiveRules agentId={agentId} agentName={agentName} platforms={items} /> : null}
    </div>
  );
}
