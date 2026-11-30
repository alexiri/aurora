"use client";

import { useState, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { ConfirmAction } from "@/components/ui/confirm-dialog";
import { CheckboxField } from "@/components/ui/form";
import { Notice } from "@/components/ui/notice";
import {
  usePatchIntegration,
  useRegenerateDoorbell,
  type ChannelIntegration,
  type IntegrationOwner,
} from "@/lib/api/channels";
import { hasCapability, type ConnectorInfo } from "@/lib/api/connectors";
import { hasDoorbell, isTrackerConnector, type Doorbell } from "@/lib/channels";
import { everyOrganizationText } from "@/lib/chat-platforms";

import { DoorbellDialog } from "./doorbell-dialog";
import { MutationError } from "./shared";
import { SsoSettings, ssoConfig, ssoOf } from "./sso-settings";

const autolinkWarning = (who: string) =>
  `This extends trust to the chat platform host: it can create links, and therefore speak and approve as ${who} whose verified email it asserts.`;

/** RFE-001: admin opt-in for verified-email auto-linking (default off), with a confirm step. */
function AutolinkSwitch({
  integration,
  onChange,
  pending,
}: {
  integration: ChannelIntegration;
  onChange: (on: boolean) => void;
  pending: boolean;
}) {
  const on = (integration.config as Record<string, unknown>).verified_email_autolink === true;
  const instance = integration.scope === "instance";
  const [asking, setAsking] = useState<boolean | null>(null);
  return (
    <div className="space-y-2">
      <CheckboxField
        id={`autolink-${integration.id}`}
        label="Link members automatically by verified email"
        hint={instance ? everyOrganizationText(integration.tenant_label) : undefined}
        checked={on}
        disabled={pending || asking !== null}
        onChange={(v) => setAsking(v)}
      />
      {asking !== null ? (
        <Notice tone="pending" role="alertdialog" aria-label="Confirm automatic linking" className="space-y-2">
          <p>
            {asking
              ? autolinkWarning(instance ? `any member of every organization that uses ${integration.tenant_label}` : "any of your members")
              : "Members will be asked to sign in to link their accounts. Existing links stay."}
          </p>
          <div className="flex gap-2">
            <Button
              size="sm"
              disabled={pending}
              onClick={() => {
                onChange(asking);
                setAsking(null);
              }}
            >
              {asking ? "Confirm enable" : "Confirm disable"}
            </Button>
            <Button variant="outline" size="sm" onClick={() => setAsking(null)}>
              Cancel
            </Button>
          </div>
        </Notice>
      ) : null}
    </div>
  );
}

/**
 * A connection's settings, the same for an organization's own and for one the instance admins connected: the shared bot,
 * the two auto-link switches, the credentials, the webhook secret and on/off. The page adds its own buttons as
 * `children` and passes their failure as `error`.
 */
export function IntegrationSettings({
  owner,
  integration,
  connector,
  orgName,
  onUpdate,
  error,
  children,
}: {
  owner: IntegrationOwner;
  integration: ChannelIntegration;
  connector: ConnectorInfo | undefined;
  orgName?: string;
  onUpdate: () => void;
  error?: unknown;
  children?: ReactNode;
}) {
  const patch = usePatchIntegration(owner);
  const regenerate = useRegenerateDoorbell();
  const [doorbell, setDoorbell] = useState<Doorbell | null>(null);
  const disabled = integration.status === "disabled";
  const tracker = isTrackerConnector(connector);
  const platform = connector?.display_name ?? integration.connector_id;
  /** A config change sends the whole config back, without the capabilities the connector narrowed. */
  const patchConfig = (change: Record<string, unknown>) => {
    const { _capabilities: _drop, ...rest } = integration.config as Record<string, unknown>;
    void _drop;
    patch.mutate({ id: integration.id, body: { config: { ...rest, ...change } as never } });
  };
  return (
    <>
      {tracker ? null : (
        <>
          <p className="text-sm text-ink-2">
            Shared bot:{" "}
            {integration.shared_bot ? (
              <span>
                {integration.shared_bot.display_name} <code className="font-mono text-xs">{integration.shared_bot.handle}</code>
              </span>
            ) : (
              "none"
            )}
          </p>
          <p className="text-xs text-muted">Access details: stored</p>
        </>
      )}
      {connector && hasCapability(connector, "email_verified") ? (
        <AutolinkSwitch integration={integration} pending={patch.isPending} onChange={(on) => patchConfig({ verified_email_autolink: on })} />
      ) : null}
      <SsoSettings
        id={integration.id}
        platform={platform}
        server={integration.tenant_label}
        tracker={tracker}
        orgName={orgName}
        everyOrganization={integration.scope === "instance"}
        value={ssoOf(integration.config as Record<string, unknown>)}
        seen={integration.sso_username_seen}
        disabled={patch.isPending}
        onChange={(v) => patchConfig(ssoConfig(v))}
      />
      <div className="flex flex-wrap gap-2">
        {connector && !tracker ? (
          <Button variant="outline" size="sm" onClick={onUpdate}>
            Update credentials
          </Button>
        ) : null}
        {connector && hasDoorbell(connector) ? (
          <ConfirmAction
            label="Generate a new secret"
            size="sm"
            variant="outline"
            danger={false}
            title="Generate a new webhook secret?"
            description="The old secret stops working at once. Put the new one into the webhook on the server."
            confirmLabel="Generate"
            pending={regenerate.isPending}
            onConfirm={() =>
              regenerate.mutate(integration.id, {
                onSuccess: (d) => {
                  setDoorbell(d);
                  regenerate.reset();
                },
              })
            }
          />
        ) : null}
        <Button
          variant="outline"
          size="sm"
          disabled={patch.isPending}
          onClick={() => patch.mutate({ id: integration.id, body: { status: disabled ? "active" : "disabled" } })}
        >
          {disabled ? "Turn on" : "Turn off"}
        </Button>
        {children}
      </div>
      <MutationError error={patch.error ?? error ?? regenerate.error} />
      <DoorbellDialog doorbell={doorbell} platform={platform} host={integration.tenant_label} onClose={() => setDoorbell(null)} />
    </>
  );
}
