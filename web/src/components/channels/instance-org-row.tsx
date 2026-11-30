"use client";

import { useState, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Notice } from "@/components/ui/notice";
import { SwitchField } from "@/components/ui/switch";
import { useSetOrgUse, type ChannelIntegration } from "@/lib/api/channels";
import { useConnectorAvailability, type ConnectorInfo } from "@/lib/api/connectors";
import { isTrackerConnector } from "@/lib/channels";
import { INSTANCE_ADMINS_LINE, usageText } from "@/lib/chat-platforms";

import { platformName } from "./connector-blocked";
import { IntegrationAgents } from "./integration-agents";
import { MutationError, StatusChip } from "./shared";
import { UserLinks } from "./user-links";

/** A row of a connection the instance admins made: its label, platform and who set it up; no settings. */
function Row({ label, platform, chip, children }: { label: string; platform: string; chip?: ReactNode; children?: ReactNode }) {
  return (
    <li className="space-y-3 rounded-card border border-line bg-surface p-4 shadow-card sm:p-5" data-testid="org-instance-row">
      <div className="space-y-1">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <h3 className="min-w-0 break-words font-display text-base font-semibold text-ink">{label}</h3>
          <span className="text-sm text-ink-2">{platform}</span>
          {chip}
        </div>
        <p className="text-sm text-ink-2">{INSTANCE_ADMINS_LINE}</p>
      </div>
      {children}
    </li>
  );
}

/**
 * (P6-ICH-3, `14 §15`, C-1217, C-1220) What an organization's owners and admins see of a connection offered to their
 * organization: their agents on it, the **Use in <Org>** switch (switching off asks first, with this organization's
 * counts) and **Linked people**: their own members' links, read-only.
 */
export function InstanceOrgRow({
  orgId,
  orgName,
  integration,
  connector,
}: {
  orgId: string;
  orgName: string;
  integration: ChannelIntegration;
  connector: ConnectorInfo | undefined;
}) {
  const use = useSetOrgUse(orgId);
  const [asking, setAsking] = useState(false);
  const [links, setLinks] = useState(false);
  const inUse = integration.in_use !== false;
  const here = integration.usage_here ?? { presences: 0, bindings: 0, dm_defaults: 0 };
  const counts = usageText(here);
  const label = integration.tenant_label;
  return (
    <Row label={label} platform={connector?.display_name ?? integration.connector_id} chip={<StatusChip status={integration.status} />}>
      {integration.status_reason ? <Notice tone="neutral">{integration.status_reason}</Notice> : null}
      {/* (FIX-314, C-1231) This organization's agents on it, in place of a bare count. */}
      <IntegrationAgents orgId={orgId} orgName={orgName} integration={integration} tracker={isTrackerConnector(connector)} />
      <div data-testid="org-use-switch">
        <SwitchField
          id={`use-${integration.id}`}
          label={`Use in ${orgName}`}
          hint={inUse ? "Agents of this organization can use it." : "Switched off: agents of this organization don't answer on it."}
          checked={inUse}
          disabled={use.isPending}
          onChange={(on) => (on ? use.mutate({ id: integration.id, in_use: true }) : setAsking(true))}
        />
      </div>
      <Button variant="outline" size="sm" aria-expanded={links} onClick={() => setLinks((v) => !v)}>
        {links ? "Hide linked people" : "Linked people"}
      </Button>
      <MutationError error={use.error} />
      {links ? <UserLinks integration={integration} readOnly /> : null}
      <ConfirmDialog
        open={asking}
        onOpenChange={setAsking}
        title={`Stop using ${label} in ${orgName}?`}
        description={`${counts ? `${orgName} has ${counts} on it. ` : ""}Your agents stop answering on ${label} until you switch it back on. Nothing is deleted.`}
        confirmLabel="Switch off"
        busy={use.isPending}
        onConfirm={() => {
          setAsking(false);
          use.mutate({ id: integration.id, in_use: false });
        }}
      />
    </Row>
  );
}

/**
 * A member's view of the same rows. Members can't read the organization's list, so these come from connector
 * availability, which covers all of the person's organizations: only those served to this one are shown.
 */
export function MemberChatPlatformRows({ orgId }: { orgId: string }) {
  const availability = useConnectorAvailability();
  const rows = (availability.data?.items ?? []).flatMap((t) =>
    // A failed or older answer simply shows no row.
    (t.instance_integrations ?? []).filter((i) => i.org_ids?.includes(orgId)).map((i) => ({ ...i, platform: platformName(t) })),
  );
  if (rows.length === 0) return null;
  return (
    <ul className="space-y-3" aria-label="Connected chat platforms">
      {rows.map((r) => (
        <Row key={r.integration_id} label={r.tenant_label} platform={r.platform} />
      ))}
    </ul>
  );
}
