"use client";

import { useState, type FormEvent } from "react";

import { IntegrationDialog } from "@/components/channels/integration-dialog";
import { IntegrationSettings } from "@/components/channels/integration-settings";
import { InstanceWhereAgentsAnswer } from "@/components/channels/where-agents-answer-levels";
import { MutationError, StatusChip } from "@/components/channels/shared";
import { EVERY_ORGANIZATION, servingBody, servingError, WhoUsesChoice, type Serving } from "@/components/channels/who-uses";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { ConfirmDialog, FormDialog } from "@/components/ui/confirm-dialog";
import { DataTable, Td, Th } from "@/components/ui/data-table";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import { Notice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { DangerZone, Section } from "@/components/ui/section";
import { TypeToConfirm } from "@/components/ui/type-to-confirm";
import {
  useAdminIntegrations,
  useDeleteIntegration,
  useDeleteUserLink,
  useIntegrationUserLinks,
  useSetServedOrgs,
  type AdminChannelIntegration,
} from "@/lib/api/channels";
import { useConnectors, type ConnectorAdmin } from "@/lib/api/connectors";
import { useAdminOrgs } from "@/lib/api/freeze";
import { isTrackerConnector, linkMethodLabel } from "@/lib/channels";
import { lossText, servedSummary, totalUsage, usageText } from "@/lib/chat-platforms";
import { plural } from "@/lib/utils";
import { personName } from "@/lib/workspace-name";

const OWNER = { kind: "instance" } as const;

/** What saving a new "Who uses it" takes away, in words; `null` when it takes nothing away. */
function removalText(row: AdminChannelIntegration, next: Serving, allIds: string[]): string | null {
  const had = (id: string) => row.serves !== "selected" || (row.served_org_ids ?? []).includes(id);
  const has = (id: string) => next.serves === "all" || next.orgIds.includes(id);
  const losers = row.usage.filter((u) => had(u.org_id) && !has(u.org_id) && usageText(u) !== "");
  if (losers.length > 0) return losers.map((u) => lossText(u.org_name, u)).join(" ");
  const known = row.serves === "selected" ? (row.served_org_ids ?? []) : allIds;
  const removed = next.serves === "selected" && known.some((id) => !has(id));
  return removed ? `The organizations you leave out can't use ${row.tenant_label} any more. Nothing is deleted.` : null;
}

function WhoUses({ row }: { row: AdminChannelIntegration }) {
  const orgs = useAdminOrgs(false);
  const save = useSetServedOrgs();
  const [editing, setEditing] = useState(false);
  const [serving, setServing] = useState<Serving>(EVERY_ORGANIZATION);
  const [wrong, setWrong] = useState<string | null>(null);
  const [asking, setAsking] = useState<string | null>(null);
  const names = new Map((orgs.data?.items ?? []).map((o) => [o.id, o.name]));
  const chosen = (row.served_org_ids ?? []).map((id) => names.get(id)).filter((n): n is string => !!n);

  const open = () => {
    save.reset();
    setWrong(null);
    setServing({ serves: row.serves ?? "all", orgIds: row.served_org_ids ?? [] });
    setEditing(true);
  };
  const send = () => save.mutate({ id: row.id, body: servingBody(serving) }, { onSuccess: () => { setAsking(null); setEditing(false); } });
  function submit(e: FormEvent) {
    e.preventDefault();
    const error = servingError(serving);
    setWrong(error);
    if (error) return;
    const loses = removalText(row, serving, [...names.keys()]);
    if (loses) setAsking(loses);
    else send();
  }

  return (
    <div data-testid="instance-who-uses">
      <Section
        id="instance-who"
        title="Who uses it"
        actions={
          <Button variant="outline" size="sm" onClick={open}>
            Change who uses it
          </Button>
        }
      >
        <Card>
          <p className="text-sm font-medium text-ink">{servedSummary(row.serves, row.served_org_ids)}</p>
          <p className="mt-1 break-words text-sm text-ink-2">
            {row.serves === "selected"
              ? chosen.join(", ")
              : "Also organizations created later. An organization's owners and admins can switch it off for their organization."}
          </p>
        </Card>
      </Section>
      <FormDialog
        open={editing && asking === null}
        onOpenChange={(o) => !o && setEditing(false)}
        title={`Who uses ${row.tenant_label}`}
        submitLabel="Save"
        size="md"
        busy={save.isPending}
        error={save.error}
        onSubmit={submit}
      >
        <WhoUsesChoice value={serving} onChange={(v) => { setServing(v); setWrong(null); }} error={wrong} />
      </FormDialog>
      <ConfirmDialog
        open={asking !== null}
        onOpenChange={(o) => !o && setAsking(null)}
        title={`Change who uses ${row.tenant_label}?`}
        description={asking ?? ""}
        confirmLabel="Change who uses it"
        danger
        busy={save.isPending}
        onConfirm={send}
      >
        {save.error ? <MutationError error={save.error} /> : null}
      </ConfirmDialog>
    </div>
  );
}

function LinkedPeople({ row }: { row: AdminChannelIntegration }) {
  const q = useIntegrationUserLinks(row.id, true);
  const del = useDeleteUserLink(row.id);
  return (
    <div data-testid="instance-linked-people">
      <Section id="instance-people" title="Linked people" description="People whose chat account is linked to them here.">
        {q.isPending ? (
          <Loading />
        ) : q.isError ? (
          <ErrorState error={q.error} onRetry={() => void q.refetch()} />
        ) : q.data.items.length === 0 ? (
          <EmptyState title="Nobody is linked yet">People link their account the first time they write to an agent.</EmptyState>
        ) : (
          <>
            <DataTable caption="Linked people" stackBelow={900} fit>
              <thead>
                <tr>
                  <Th>Person</Th>
                  <Th>Chat account</Th>
                  <Th>Linked by</Th>
                  <Th>Organizations</Th>
                  <Th>
                    <span className="sr-only">Actions</span>
                  </Th>
                </tr>
              </thead>
              <tbody>
                {q.data.items.map((l) => {
                  const name = personName(l.user.display_name);
                  return (
                    <tr key={l.id}>
                      <Td cell="title">
                        <span className="block font-medium text-ink">{name}</span>
                        <span className="block break-all text-xs text-muted">{l.user.email}</span>
                      </Td>
                      <Td label="Chat account">
                        <code className="break-all font-mono text-xs text-ink-2">{l.platform_user_ref}</code>
                      </Td>
                      <Td label="Linked by">{linkMethodLabel(l.method)}</Td>
                      <Td label="Organizations">{l.orgs?.length ? l.orgs.map((o) => o.name).join(", ") : "—"}</Td>
                      <Td cell="actions" className="text-right">
                        <Button variant="outline" size="sm" aria-label={`Unlink ${name}`} disabled={del.isPending} onClick={() => del.mutate(l.id)}>
                          Unlink
                        </Button>
                      </Td>
                    </tr>
                  );
                })}
              </tbody>
            </DataTable>
            {q.data.truncated ? <MoreNotShown what="links" /> : null}
          </>
        )}
        <MutationError error={del.error} />
      </Section>
    </div>
  );
}

function Delete({ row, noun, onDeleted }: { row: AdminChannelIntegration; noun: string; onDeleted: () => void }) {
  const del = useDeleteIntegration(OWNER);
  const [open, setOpen] = useState(false);
  const counts = usageText(totalUsage(row.usage));
  const across = plural(row.usage.length, "organization");
  const consequence = `${
    counts ? `Deleting ${row.tenant_label} removes ${counts} across ${across}.` : `No organization has anything on ${row.tenant_label} yet.`
  } People lose their links to it. This can't be undone.`;
  return (
    <DangerZone id="instance-delete" title={`Delete this ${noun}`} description="Deletes it for every organization that uses it.">
      <Button variant="danger" onClick={() => setOpen(true)}>
        Delete
      </Button>
      <TypeToConfirm
        open={open}
        onOpenChange={setOpen}
        title={`Delete ${row.tenant_label}?`}
        consequence={consequence}
        noun={noun}
        name={row.tenant_label}
        confirmLabel="Delete for every organization"
        run={() => del.mutateAsync(row.id)}
        onDone={onDeleted}
      />
    </DangerZone>
  );
}

/** (P6-ICH-3, `14 §15`) One connection of the instance admins: its settings, who uses it, linked people, delete. */
export function InstanceIntegrationPage({ connector, id, onBack }: { connector: ConnectorAdmin; id: string; onBack: () => void }) {
  const q = useAdminIntegrations(connector.id, "instance");
  const info = useConnectors().data?.items.find((c) => c.id === connector.id);
  const [updating, setUpdating] = useState(false);
  const row = q.data?.items.find((r) => r.id === id);
  const back = (
    <Button variant="outline" onClick={onBack}>
      Back to {connector.display_name}
    </Button>
  );
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  if (!row) {
    return (
      <div className="space-y-4">
        <p className="text-sm text-ink-2">It is no longer connected.</p>
        {back}
      </div>
    );
  }
  const noun = isTrackerConnector(info) ? "server" : "chat platform";
  return (
    <div className="space-y-8">
      <PageHeader
        title={row.tenant_label}
        description={
          <span className="flex flex-wrap items-center gap-2">
            <span>{connector.display_name}</span>
            <StatusChip status={row.status} />
          </span>
        }
        actions={back}
      />
      {row.status_reason ? <Notice tone="neutral">{row.status_reason}</Notice> : null}
      <Section id="instance-settings" title="Settings" description="They apply to every organization that uses it." card>
        <div className="space-y-3">
          <IntegrationSettings owner={OWNER} integration={row} connector={info} onUpdate={() => setUpdating(true)} />
        </div>
      </Section>
      <WhoUses row={row} />
      {/* (P6-CHL-3) The instance's lists of this connection, and its member limit. */}
      <InstanceWhereAgentsAnswer row={row} connector={info} />
      <LinkedPeople row={row} />
      <Delete row={row} noun={noun} onDeleted={onBack} />
      {updating && info ? <IntegrationDialog owner={OWNER} connector={info} existing={row} onClose={() => setUpdating(false)} /> : null}
    </div>
  );
}
