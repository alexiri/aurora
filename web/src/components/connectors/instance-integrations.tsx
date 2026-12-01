"use client";

import { useState } from "react";

import { IntegrationDialog } from "@/components/channels/integration-dialog";
import { IntegrationStepper } from "@/components/channels/integration-stepper";
import { PromoteDialog, type Promotable } from "@/components/channels/promote-dialog";
import { StatusChip } from "@/components/channels/shared";
import { TrackerStepper } from "@/components/channels/tracker-stepper";
import { InstanceChannelLists } from "@/components/channels/where-agents-answer-levels";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { DataTable, Td, Th } from "@/components/ui/data-table";
import { Fold } from "@/components/ui/fold";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import { ItemList, ListRow, Section } from "@/components/ui/section";
import { useAdminIntegrations, type AdminChannelIntegration } from "@/lib/api/channels";
import { formFields, needsProbe, useConnectors, type ConnectorAdmin, type ConnectorInfo } from "@/lib/api/connectors";
import { CARD_TITLE } from "@/lib/channel-rules";
import { isTrackerConnector } from "@/lib/channels";
import { servedSummary, totalUsage } from "@/lib/chat-platforms";

/** The connect flow of a platform: the organization's own steps, with **Who uses it** (`14 §15`). */
function ConnectForOrganizations({ connector, onClose }: { connector: ConnectorInfo; onClose: () => void }) {
  const owner = { kind: "instance" } as const;
  if (isTrackerConnector(connector)) return <TrackerStepper owner={owner} connector={connector} onClose={onClose} />;
  if (needsProbe(formFields(connector.integration_setup))) {
    return <IntegrationStepper owner={owner} connector={connector} onClose={onClose} />;
  }
  return <IntegrationDialog owner={owner} connector={connector} onClose={onClose} />;
}

function Table({ rows, onOpen }: { rows: AdminChannelIntegration[]; onOpen: (id: string) => void }) {
  return (
    <DataTable caption="Connected for organizations" stackBelow={900} fit>
      <thead>
        <tr>
          <Th>Name</Th>
          <Th>Who uses it</Th>
          <Th>Agents connected</Th>
          <Th>Status</Th>
        </tr>
      </thead>
      <tbody>
        {rows.map((r) => (
          <tr key={r.id}>
            <Td cell="title">
              <button type="button" className="min-h-6 break-all text-left font-medium text-link underline" onClick={() => onOpen(r.id)}>
                {r.tenant_label}
              </button>
            </Td>
            <Td label="Who uses it">{servedSummary(r.serves, r.served_org_ids)}</Td>
            <Td label="Agents connected">{totalUsage(r.usage).presences}</Td>
            <Td label="Status">
              <StatusChip status={r.status} />
            </Td>
          </tr>
        ))}
      </tbody>
    </DataTable>
  );
}

/** (FIX-317) The instance's lists of one organization's connection, read when its fold opens. */
function ConnectionLists({ row, connector }: { row: AdminChannelIntegration; connector: ConnectorInfo | undefined }) {
  const [open, setOpen] = useState(false);
  return (
    <Fold summary={CARD_TITLE} onToggle={setOpen} className="px-3 py-2" data-testid={`org-connection-lists-${row.id}`}>
      {open ? (
        <div className="mt-3">
          <InstanceChannelLists row={row} connector={connector} />
        </div>
      ) : null}
    </Fold>
  );
}

/**
 * The organizations' own connections of this platform, read when the fold opens: each takes the instance's channel lists
 * (C-1224) and can be promoted (C-1219).
 */
function ByOrganizations({ connectorId, connector }: { connectorId: string; connector: ConnectorInfo | undefined }) {
  const [open, setOpen] = useState(false);
  const [target, setTarget] = useState<Promotable | null>(null);
  const q = useAdminIntegrations(connectorId, "org", open);
  return (
    <Fold summary="Connected by an organization" onToggle={setOpen}>
      <div className="mt-3 space-y-3">
        {!open ? null : q.isPending ? (
          <Loading />
        ) : q.isError ? (
          <ErrorState error={q.error} onRetry={() => void q.refetch()} />
        ) : q.data.items.length === 0 ? (
          <p className="text-sm text-muted">No organization has connected its own.</p>
        ) : (
          <>
            <ItemList aria-label="Connected by an organization" className="shadow-none">
              {q.data.items.map((r) => (
                <ListRow
                  key={r.id}
                  below={<ConnectionLists row={r} connector={connector} />}
                  actions={
                    r.org ? (
                      <Button
                        variant="outline"
                        size="sm"
                        aria-label={`Make available to every organization… (${r.tenant_label})`}
                        onClick={() => setTarget({ id: r.id, label: r.tenant_label, org: r.org! })}
                      >
                        Make available to every organization…
                      </Button>
                    ) : null
                  }
                >
                  <span className="min-w-0 break-all text-sm font-medium text-ink">{r.tenant_label}</span>
                  <span className="text-sm text-ink-2">{r.org?.name}</span>
                  <StatusChip status={r.status} />
                </ListRow>
              ))}
            </ItemList>
            {q.data.truncated ? <MoreNotShown what="connections" /> : null}
          </>
        )}
      </div>
      {target ? <PromoteDialog target={target} onClose={() => setTarget(null)} onDone={() => setTarget(null)} /> : null}
    </Fold>
  );
}

/**
 * (P6-ICH-3, `14 §15`) On a platform's page in Administration: what the instance admins connected for every
 * organization or selected ones, **Connect for organizations**, and the organizations' own connections to promote.
 */
export function InstanceIntegrationsSection({ connector, onOpen }: { connector: ConnectorAdmin; onOpen: (id: string) => void }) {
  const q = useAdminIntegrations(connector.id, "instance");
  const info = useConnectors().data?.items.find((c) => c.id === connector.id);
  const [connecting, setConnecting] = useState(false);
  return (
    <div data-testid="instance-integrations">
      <Section
        id="detail-instance"
        title="Connected for organizations"
        description={`${connector.display_name} teams and servers you connect once, for every organization or the ones you choose.`}
        actions={info ? <Button onClick={() => setConnecting(true)}>Connect for organizations</Button> : null}
      >
        {info ? null : (
          <p className="text-sm text-ink-2">{connector.display_name} can be connected here once it is running.</p>
        )}
        {q.isPending ? (
          <Loading />
        ) : q.isError ? (
          <ErrorState error={q.error} onRetry={() => void q.refetch()} />
        ) : q.data.items.length === 0 ? (
          <EmptyState title="Nothing connected for organizations yet">
            Connect a team or server once, and the organizations you choose can use it.
          </EmptyState>
        ) : (
          <>
            <Table rows={q.data.items} onOpen={onOpen} />
            {q.data.truncated ? <MoreNotShown what="connections" /> : null}
          </>
        )}
        <ByOrganizations connectorId={connector.id} connector={info} />
        {connecting && info ? <ConnectForOrganizations connector={info} onClose={() => setConnecting(false)} /> : null}
      </Section>
    </div>
  );
}
