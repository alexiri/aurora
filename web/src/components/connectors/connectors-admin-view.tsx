"use client";

import { useState } from "react";

import { InstanceLimitCard } from "@/components/channels/where-agents-answer-levels";
import { SecretOnce } from "@/components/ui/secret-once";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { PageHeader } from "@/components/ui/page-header";
import { Section } from "@/components/ui/section";
import { useAdminConnectors } from "@/lib/api/connectors";

import { AddConnectorFlow } from "./add-connector";
import { ConnectorCard } from "./connector-card";
import { ConnectorDetail } from "./connector-detail";
import { HostTokens } from "./host-tokens";
import { InstanceIntegrationPage } from "./instance-integration-page";
import { PlatformsList } from "./platforms-list";
import { SelfHostedProvision } from "./self-hosted-provision";

export { ManifestDiff, ManifestSummary, diffManifest, type Change } from "./manifest-views";

type View =
  | { kind: "list" }
  | { kind: "add" }
  | { kind: "self-hosted" }
  | { kind: "detail"; id: string }
  /** (P6-ICH-3) One connection the instance admins made, on platform `id`. */
  | { kind: "integration"; id: string; integration: string };

/** Admin → Connectors: the list, Add connector, the self-hosted path, and a managed connector's detail. */
export function ConnectorsAdminView() {
  const q = useAdminConnectors();
  const [view, setView] = useState<View>({ kind: "list" });
  const [secret, setSecret] = useState<{ id: string; token: string } | null>(null);
  const list = () => setView({ kind: "list" });

  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;

  const detail = view.kind === "detail" || view.kind === "integration" ? q.data.items.find((c) => c.id === view.id) : undefined;

  let body;
  if (view.kind === "integration" && detail) {
    body = <InstanceIntegrationPage connector={detail} id={view.integration} onBack={() => setView({ kind: "detail", id: detail.id })} />;
  } else if (view.kind === "detail" && detail) {
    body = <ConnectorDetail c={detail} onBack={list} onOpenIntegration={(integration) => setView({ kind: "integration", id: detail.id, integration })} />;
  } else if (view.kind === "add") {
    body = (
      <>
        <AddConnectorFlow onSelfHosted={() => setView({ kind: "self-hosted" })} onAdded={(id) => setView({ kind: "detail", id })} />
        <Button variant="outline" onClick={list}>
          Cancel
        </Button>
      </>
    );
  } else if (view.kind === "self-hosted") {
    body = <SelfHostedProvision onToken={(id, token) => { setSecret({ id, token }); list(); }} onCancel={list} />;
  } else {
    // (P5-REFINE-18 #7, admin-6) Platforms first; the connector machinery sits in one closed fold on the same page.
    body = (
      <>
        <PlatformsList connectors={q.data.items} onAdd={() => setView({ kind: "add" })} onManage={(id) => setView({ kind: "detail", id })} />
        {/* (P6-CHL-3) Settings section `channels` lives here: All settings and Set in Helm link to this page. */}
        <InstanceLimitCard />
        <details className="group rounded-card border border-line bg-surface shadow-card" data-testid="chat-platforms-advanced">
          <summary className="flex min-h-11 cursor-pointer list-none items-center justify-between gap-3 px-4 py-3 text-sm font-semibold text-ink">
            Advanced · connector hosts, tokens and replicas
            <span aria-hidden="true" className="text-ink-2 transition-transform group-open:rotate-90">
              →
            </span>
          </summary>
          <div className="space-y-6 border-t border-line p-4">
            <Section id="conn-list" title="Connectors">
              {q.data.items.length === 0 ? (
                <EmptyState title="No chat platforms">Add one to let organizations connect to it.</EmptyState>
              ) : (
                <ul className="space-y-4">
                  {q.data.items.map((c) => (
                    <ConnectorCard key={c.id} c={c} onManage={(id) => setView({ kind: "detail", id })} onToken={(id, token) => setSecret({ id, token })} />
                  ))}
                </ul>
              )}
            </Section>
            <HostTokens />
          </div>
        </details>
      </>
    );
  }

  return (
    <div className="space-y-8">
      {detail ? null : (
        <PageHeader
          title="Chat platforms"
          description="Where people can talk to agents."
          className="mb-6"
        />
      )}
      {body}
      <SecretOnce
        secret={secret?.token ?? null}
        title="Copy the chat platform token"
        description={`Token for chat platform "${secret?.id ?? ""}". You won't see it again, so give it to the chat platform host now.`}
        onClose={() => setSecret(null)}
      />
    </div>
  );
}
