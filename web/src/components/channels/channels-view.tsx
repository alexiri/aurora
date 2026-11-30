"use client";

import { useState } from "react";

import { fmtDate } from "@/components/account/key-table";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { ConfirmAction } from "@/components/ui/confirm-dialog";
import { Notice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { Section } from "@/components/ui/section";
import { useDeleteIntegration, useIntegrations, type ChannelIntegration, type IntegrationOwner } from "@/lib/api/channels";
import { formFields, needsProbe, useConnectorAvailability, useConnectors, type ConnectorInfo } from "@/lib/api/connectors";
import { askersPhrase } from "@/components/overview/setup-request-row";
import { StatusLine } from "@/components/ui/status-line";
import { useOrgSetupRequests, type AppSetupRequest } from "@/lib/api/app-setup-requests";
import { useOrg, useSession } from "@/lib/api/queries";
import { isTrackerConnector } from "@/lib/channels";
import { EVERY_ORGANIZATION_LINE } from "@/lib/chat-platforms";

import { ConnectorBlocked, NoConnectorsYet } from "./connector-blocked";
import { InstanceOrgRow } from "./instance-org-row";
import { IntegrationAgents } from "./integration-agents";
import { IntegrationDialog } from "./integration-dialog";
import { IntegrationSettings } from "./integration-settings";
import { IntegrationStepper } from "./integration-stepper";
import { TrackerStepper } from "./tracker-stepper";
import { firstNameOf, personName } from "@/lib/workspace-name";
import { StatusChip } from "./shared";
import { UserLinks } from "./user-links";
import { OrgWhereAgentsAnswer } from "./where-agents-answer-levels";

function IntegrationRow({
  orgId,
  integration,
  connector,
  onUpdate,
}: {
  orgId: string;
  integration: ChannelIntegration;
  connector: ConnectorInfo | undefined;
  onUpdate: () => void;
}) {
  const owner: IntegrationOwner = { kind: "org", orgId };
  const del = useDeleteIntegration(owner);
  const org = useOrg(orgId);
  const [links, setLinks] = useState(false);
  return (
    <li className="space-y-3 rounded-card border border-line bg-surface p-4 shadow-card sm:p-5">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h3 className="font-display text-base font-semibold text-ink">{integration.tenant_label}</h3>
        <span className="text-sm text-ink-2">{connector?.display_name ?? integration.connector_id}</span>
        <StatusChip status={integration.status} />
        <span className="text-xs text-muted sm:ml-auto">Added {fmtDate(integration.created_at)}</span>
      </div>
      {integration.status_reason ? <Notice tone="pending">{integration.status_reason}</Notice> : null}
      <IntegrationSettings
        owner={owner}
        integration={integration}
        connector={connector}
        orgName={org.data?.name}
        onUpdate={onUpdate}
        error={del.error}
      >
        <Button variant="outline" size="sm" aria-expanded={links} onClick={() => setLinks((v) => !v)}>
          {links ? "Hide user links" : "User links"}
        </Button>
        <ConfirmAction
          label="Remove"
          size="sm"
          title="Remove this chat platform?"
          description="The agent stops answering in it and people lose their links to it. Messages already sent stay where they are."
          confirmLabel="Remove"
          pending={del.isPending}
          onConfirm={() => del.mutate(integration.id)}
        />
      </IntegrationSettings>
      {links ? <UserLinks integration={integration} /> : null}
      {/* (FIX-314, C-1231) The organization's agents on this connection. */}
      <IntegrationAgents orgId={orgId} orgName={org.data?.name ?? "this organization"} integration={integration} tracker={isTrackerConnector(connector)} />
    </li>
  );
}

/** "Carol Member", "Bob Builder and Carol Member", "Bob Builder, Carol Member and 2 others" (SEC-135: display names only). */
function askerNames(r: AppSetupRequest): string {
  const { who } = askersPhrase(r.askers.map((a) => personName(a.display_name)));
  return who;
}

/** "Carol gets" for one asker (by first name), "they get" for several. */
function gets(r: AppSetupRequest): string {
  return r.askers.length === 1 ? `${firstNameOf(r.askers[0]!.display_name) ?? "They"} gets` : "they get";
}

export function ChannelsView({ orgId }: { orgId: string }) {
  const org = useOrg(orgId);
  // (P5-REFINE-17 org-1, C-1047) The chat platform asks people made (owners and admins read them; the route 404s for others).
  const isOrgAdmin = org.data?.my_role === "owner" || org.data?.my_role === "admin";
  const requests = useOrgSetupRequests(orgId, isOrgAdmin);
  const asks = (requests.data ?? []).filter((r) => r.subject === "chat_platform");
  const integrations = useIntegrations(orgId);
  const connectors = useConnectors();
  const availability = useConnectorAvailability();
  const session = useSession();
  const [adding, setAdding] = useState<ConnectorInfo | null>(null);
  const [updating, setUpdating] = useState<ChannelIntegration | null>(null);
  const owner: IntegrationOwner = { kind: "org", orgId };

  if (integrations.isPending || connectors.isPending) return <Loading />;
  if (integrations.isError) return <ErrorState error={integrations.error} onRetry={() => integrations.refetch()} />;
  if (connectors.isError) return <ErrorState error={connectors.error} onRetry={() => connectors.refetch()} />;

  const byId = new Map(connectors.data.items.map((c) => [c.id, c]));
  // Types that exist but are not usable yet, each with who acts next (C-712). A failed
  // availability read only loses these notes; the usable connectors above still work.
  const blocked = (availability.data?.items ?? []).filter((a) => a.setup_state !== "active");
  const admins = availability.data?.instance_admins ?? [];
  const isInstanceAdmin = session.data?.user.is_instance_admin === true;
  const updatingConnector = updating ? (byId.get(updating.connector_id) ?? null) : null;
  // (P6-INSTCHAT, C-1220) Platforms the instance admins already connected for this organization.
  const offered = new Set(integrations.data.items.filter((i) => i.scope === "instance").map((i) => i.connector_id));

  return (
    <div className="space-y-8">
      <PageHeader
        title={org.data?.name ? `Chat platforms in ${org.data.name}` : "Chat platforms"}
        description={`Let people talk to agents from the chat tools ${org.data?.name ?? "your organization"} already uses.`}
        className="mb-6"
      />

      <Section id="connectors" title="Add a chat platform">
        {connectors.data.items.length > 0 ? (
          <ul className="space-y-3" aria-label="Chat platforms you can connect">
            {connectors.data.items.map((c) => (
              <li key={c.id} data-testid={`platform-${c.id}`} className="space-y-2">
                {/* (P5-REFINE-17 org-1) The same readiness as Administration: a running connector means Connect. */}
                <div className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-card border border-line bg-surface p-3 sm:px-4">
                  {/* eslint-disable-next-line @next/next/no-img-element */}
                  <img src={c.icon_url} alt="" width={36} height={36} className="size-9 shrink-0 rounded-control bg-subtle p-1.5" />
                  <span className="min-w-0 flex-1 basis-40">
                    <span className="block font-semibold text-ink">{c.display_name}</span>
                    <span className="block text-sm text-ink-2">{offered.has(c.id) ? EVERY_ORGANIZATION_LINE : "Ready · connector running"}</span>
                  </span>
                  <StatusLine tone="ok">Ready</StatusLine>
                  <Button aria-label={`Connect ${c.display_name}`} onClick={() => setAdding(c)}>
                    Connect
                  </Button>
                </div>
                {asks
                  .filter((r) => r.connector_type === c.id)
                  .map((r) => (
                    <Notice key={r.id} tone="accent" role="status" data-testid="platform-ask" className="flex flex-wrap items-center gap-x-4 gap-y-2">
                      <span className="min-w-0 flex-1 basis-60">
                        {askerNames(r)} asked for {c.display_name}. Connect it and {gets(r)} a notice.
                      </span>
                      <Button size="sm" variant="outline" onClick={() => setAdding(c)}>
                        Connect {c.display_name}
                      </Button>
                    </Notice>
                  ))}
              </li>
            ))}
          </ul>
        ) : null}
        {asks
          .filter((r) => !r.connector_type)
          .map((r) => (
            <Notice key={r.id} tone="accent" role="status" data-testid="platform-ask">
              {askerNames(r)} asked for a chat platform. Connect one and {gets(r)} a notice.
            </Notice>
          ))}
        {blocked.length > 0 ? (
          <ul className="space-y-2" aria-label="Chat platforms that are not ready">
            {blocked.map((b) => (
              <ConnectorBlocked key={b.type_id} item={b} admins={admins} isInstanceAdmin={isInstanceAdmin} />
            ))}
          </ul>
        ) : null}
        {connectors.data.items.length === 0 && blocked.length === 0 ? (
          <NoConnectorsYet admins={admins} isInstanceAdmin={isInstanceAdmin} />
        ) : null}
      </Section>

      <Section id="integrations" title="Connected chat platforms">
        {integrations.data.items.length === 0 ? (
          <EmptyState title="No chat platforms connected yet">Pick a chat platform above to set one up.</EmptyState>
        ) : (
          <ul className="space-y-3">
            {integrations.data.items.map((i) =>
              i.scope === "instance" ? (
                <InstanceOrgRow
                  key={i.id}
                  orgId={orgId}
                  orgName={org.data?.name ?? "this organization"}
                  integration={i}
                  connector={byId.get(i.connector_id)}
                />
              ) : (
                <IntegrationRow
                  key={i.id}
                  orgId={orgId}
                  integration={i}
                  connector={byId.get(i.connector_id)}
                  onUpdate={() => setUpdating(i)}
                />
              ),
            )}
          </ul>
        )}
      </Section>

      {/* (P6-CHL-3) The organization's member limit and channel lists: its owners and admins. */}
      {isOrgAdmin ? <OrgWhereAgentsAnswer orgId={orgId} /> : null}

      {adding ? (
        isTrackerConnector(adding) ? (
          <TrackerStepper key={adding.id} owner={owner} connector={adding} onClose={() => setAdding(null)} />
        ) : needsProbe(formFields(adding.integration_setup)) ? (
          <IntegrationStepper key={adding.id} owner={owner} connector={adding} onClose={() => setAdding(null)} />
        ) : (
          <IntegrationDialog key={adding.id} owner={owner} connector={adding} onClose={() => setAdding(null)} />
        )
      ) : null}
      {updating ? (
        <IntegrationDialog
          key={updating.id}
          owner={owner}
          connector={updatingConnector}
          existing={updating}
          onClose={() => setUpdating(null)}
        />
      ) : null}
    </div>
  );
}
