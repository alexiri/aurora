"use client";

import Link from "next/link";
import { useState } from "react";

import { Button, buttonVariants } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Notice } from "@/components/ui/notice";
import { Select } from "@/components/ui/select";
import type { ConnectorInfo } from "@/lib/api/connectors";
import { useAgents, useOrg, useWorkspaces } from "@/lib/api/queries";
import { wsRoutes } from "@/lib/routes";

/** Pick a workspace and an agent, then go to that agent's chats, where its owners connect its account. */
function PickAgent({ orgId, platform }: { orgId: string; platform: string }) {
  const org = useOrg(orgId);
  const workspaces = useWorkspaces(orgId);
  const [ws, setWs] = useState("");
  const [agent, setAgent] = useState("");
  const list = workspaces.data?.items ?? [];
  const wsRow = list.find((w) => w.id === ws) ?? list[0];
  const agents = useAgents(wsRow?.id);
  const items = agents.data?.items ?? [];
  const picked = items.find((a) => a.id === agent);
  if (workspaces.isSuccess && list.length === 0) {
    return <p className="text-sm text-muted">There is no workspace yet. Create one with an agent first.</p>;
  }
  return (
    <div className="space-y-3">
      <Field id="tracker-done-ws" label="Workspace">
        <Select
          id="tracker-done-ws"
          value={wsRow?.id ?? ""}
          onChange={(v) => {
            setWs(v);
            setAgent("");
          }}
          options={list.map((w) => ({ value: w.id, label: w.name }))}
        />
      </Field>
      <Field id="tracker-done-agent" label="Agent">
        <Select id="tracker-done-agent" value={agent} placeholder="Select…" onChange={setAgent} options={items.map((a) => ({ value: a.id, label: a.name }))} />
      </Field>
      {agents.isSuccess && items.length === 0 ? <p className="text-sm text-muted">This workspace has no agents yet.</p> : null}
      {picked && wsRow && org.data ? (
        <Link
          href={wsRoutes(org.data.slug, wsRow.slug).agent(picked.handle, { tab: "channels" })}
          className={buttonVariants({ variant: "outline" })}
        >
          Connect {picked.name}&apos;s {platform} account
        </Link>
      ) : null}
    </div>
  );
}

/** The done screen of the server stepper. */
export function TrackerDone({ orgId, connector, host, onClose }: { orgId?: string; connector: ConnectorInfo; host: string; onClose: () => void }) {
  const [picking, setPicking] = useState(false);
  return (
    <div className="space-y-4" data-testid="connected-done">
      <Notice tone="accent" role="status">
        {connector.display_name} at {host} is ready. People who own an agent&apos;s workspace can now connect the agent&apos;s own{" "}
        {connector.display_name} account.
      </Notice>
      {/* Connected by an instance admin for organizations: there is no one organization to pick an agent from. */}
      {!orgId ? null : picking ? (
        <PickAgent orgId={orgId} platform={connector.display_name} />
      ) : (
        <Button type="button" onClick={() => setPicking(true)}>
          Connect an agent&apos;s account
        </Button>
      )}
      <div>
        <Button variant="ghost" onClick={onClose}>
          Done
        </Button>
      </div>
    </div>
  );
}
