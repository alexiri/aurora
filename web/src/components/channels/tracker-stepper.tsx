"use client";

import { useState } from "react";

import { DynamicForm } from "@/components/apps/dynamic-form";
import { typedValue } from "@/components/connectors/setup-values";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Fold } from "@/components/ui/fold";
import { Notice } from "@/components/ui/notice";
import { Stepper } from "@/components/ui/stepper";
import { validateFields, visibleFields, type FieldValues } from "@/lib/api/apps";
import { useCreateIntegration, useProbeIntegration, type CreatedIntegration } from "@/lib/api/channels";
import { ApiError } from "@/lib/api/client";
import { setupFields, type ConnectorInfo, type SetupField } from "@/lib/api/connectors";
import { useOrg } from "@/lib/api/queries";
import { hasDoorbell, type Doorbell } from "@/lib/channels";

import { DoorbellDialog } from "./doorbell-dialog";
import { MutationError } from "./shared";
import { SsoSettings, ssoConfig, type SsoValue } from "./sso-settings";
import { TrackerDone } from "./tracker-done";

type Step = "server" | "people" | "polling" | "done";

const STEPS: { id: Step; label: string }[] = [
  { id: "server", label: "Server" },
  { id: "people", label: "People" },
  { id: "polling", label: "Polling and renewal" },
  { id: "done", label: "Connected" },
];

/** The server's address as the pages name it: host and base path. */
function hostOf(address: string): string {
  try {
    const u = new URL(address);
    return `${u.host}${u.pathname.replace(/\/+$/, "")}`;
  } catch {
    return address;
  }
}

/**
 * (P6-PING-4, `14 §14`) Add an issue-tracker server, driven by the connector's `integration_setup` fields: the required
 * ones are the **Server** step with **Check**; **People** is the sign-in-username switch; the others are folded under
 * **Polling and renewal**; **Connect** creates it. A generated webhook secret is never typed: the server makes it and
 * returns the webhook once, shown in the one-time-secret dialog before the done screen.
 */
export function TrackerStepper({ orgId, connector, onClose }: { orgId: string; connector: ConnectorInfo; onClose: () => void }) {
  const all = setupFields(connector.integration_setup).filter((f) => f.type !== "generated_secret");
  const first = all.filter((f) => f.required);
  const rest = all.filter((f) => !f.required);
  const org = useOrg(orgId);
  const [values, setValues] = useState<FieldValues>(() =>
    Object.fromEntries(all.filter((f) => f.default !== undefined && f.default !== null).map((f) => [f.name, String(f.default)])),
  );
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [step, setStep] = useState<Step>("server");
  const [reached, setReached] = useState<string | null>(null);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [sso, setSso] = useState<SsoValue>({ on: false, provider: "" });
  const [created, setCreated] = useState<CreatedIntegration | null>(null);
  const [doorbell, setDoorbell] = useState<Doorbell | null>(null);
  const probe = useProbeIntegration(orgId);
  const create = useCreateIntegration(orgId);
  const pending = probe.isPending || create.isPending;

  function configOf(fields: SetupField[]): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    for (const f of visibleFields(fields, values) as SetupField[]) {
      const v = values[f.name];
      if (v !== undefined && v !== "") out[f.name] = typedValue(f, v);
    }
    return out;
  }

  const serverField = first[0]?.name ?? "server_url";
  const typedHost = hostOf(values[serverField] ?? "");
  const host = reached ?? typedHost;

  function check(e: React.FormEvent) {
    e.preventDefault();
    const errs = validateFields(first, values);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    probe.mutate(
      { connector_id: connector.id, config: configOf(first) as never, credentials: {} as never },
      {
        onSuccess: (r) => {
          setReached(r.tenant_label || typedHost);
          setWarnings(r.warnings);
          setStep("people");
        },
        // A connector that cannot check first: Connect checks everything.
        onError: (err) => {
          if (err instanceof ApiError && err.code === "probe_unsupported") setStep("people");
        },
      },
    );
  }

  function connect(e: React.FormEvent) {
    e.preventDefault();
    const errs = validateFields(all, values);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    create.mutate(
      { connector_id: connector.id, config: { ...configOf(all), ...(sso.on ? ssoConfig(sso) : {}) } as never, credentials: {} as never },
      {
        onSuccess: ({ doorbell: made, ...integration }) => {
          setCreated(integration);
          setDoorbell(made ?? null);
          setStep("done");
          create.reset();
        },
      },
    );
  }

  // The webhook is shown first, alone: closing it drops the secret for good and opens the done screen.
  if (step === "done" && doorbell) {
    return <DoorbellDialog doorbell={doorbell} platform={connector.display_name} host={created?.tenant_label ?? host} onClose={() => setDoorbell(null)} />;
  }

  const hardProbeError = probe.error && !(probe.error instanceof ApiError && probe.error.code === "probe_unsupported");
  return (
    <Dialog open onOpenChange={(o) => !o && !pending && onClose()}>
      <DialogContent
        title={step === "done" ? `${connector.display_name} is connected` : `Connect ${connector.display_name}`}
        description={step === "done" ? undefined : "People tag an agent's own account, and the agent answers there."}
        header={<Stepper steps={STEPS} current={step} className="mt-3" />}
        data-testid="tracker-connect-server"
        size="md"
      >
        {step === "done" && created ? (
          <TrackerDone orgId={orgId} connector={connector} host={created.tenant_label} onClose={onClose} />
        ) : step === "server" ? (
          <form className="space-y-3" onSubmit={check} aria-busy={pending}>
            <DynamicForm fields={first} values={values} errors={errors} onChange={(n, v) => { setValues((p) => ({ ...p, [n]: v })); setReached(null); }} />
            <MutationError error={hardProbeError ? probe.error : null} />
            {probe.isPending ? (
              <p role="status" className="text-sm text-ink-2">
                Checking the server… this can take up to 10 seconds.
              </p>
            ) : null}
            <Button type="submit" size="lg" disabled={pending}>
              {probe.isPending ? "Checking…" : "Check"}
            </Button>
          </form>
        ) : step === "people" ? (
          <div className="space-y-3">
            {reached ? (
              <Notice tone="accent" role="status">
                Reached {connector.display_name} at {reached}.
              </Notice>
            ) : null}
            {warnings.map((w) => (
              <Notice key={w} tone="pending" role="status">
                {w}
              </Notice>
            ))}
            <SsoSettings
              id="new-server"
              platform={connector.display_name}
              server={host}
              tracker
              orgName={org.data?.name}
              value={sso}
              onChange={setSso}
            />
            <div className="flex flex-wrap gap-2">
              <Button type="button" variant="outline" onClick={() => setStep("server")}>
                Back
              </Button>
              <Button type="button" size="lg" onClick={() => setStep("polling")}>
                Next
              </Button>
            </div>
          </div>
        ) : (
          <form className="space-y-3" onSubmit={connect} aria-busy={pending}>
            <Fold summary="How often to check, token renewal and the webhook">
              <div className="mt-3 space-y-3">
                <DynamicForm fields={rest} values={values} errors={errors} onChange={(n, v) => setValues((p) => ({ ...p, [n]: v }))} />
              </div>
            </Fold>
            {hasDoorbell(connector) ? (
              <div className="space-y-1">
                <p className="text-sm text-ink-2">
                  Optional: a webhook makes agents answer at once instead of within {values.poll_seconds || "30"} s.
                </p>
                <p className="text-xs text-muted">Its address and secret are shown once, after you connect.</p>
              </div>
            ) : null}
            <MutationError error={create.error} />
            {create.isPending ? (
              <p role="status" className="text-sm text-ink-2">
                Checking the server… this can take up to 10 seconds.
              </p>
            ) : null}
            <div className="flex flex-wrap gap-2">
              <Button type="button" variant="outline" disabled={pending} onClick={() => setStep("people")}>
                Back
              </Button>
              <Button type="submit" size="lg" disabled={pending}>
                {create.isPending ? "Connecting…" : "Connect"}
              </Button>
            </div>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
