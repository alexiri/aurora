"use client";

import { useState } from "react";

import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Field } from "@/components/ui/field";
import { Notice } from "@/components/ui/notice";
import { Select } from "@/components/ui/select";
import { SwitchField } from "@/components/ui/switch";
import { useInstance } from "@/lib/api/queries";
import { ssoHelpText, ssoWarningText, ssoWithoutText } from "@/lib/channels";
import { everyOrganizationText } from "@/lib/chat-platforms";

export interface SsoValue {
  on: boolean;
  provider: string;
}

/** What the integration's `config` says now. */
export function ssoOf(config: Record<string, unknown>): SsoValue {
  return {
    on: config.sso_username_autolink === true,
    provider: typeof config.identity_provider === "string" ? config.identity_provider : "",
  };
}

/** The two config keys to save for a choice (the other keys are untouched). */
export function ssoConfig(v: SsoValue): Record<string, unknown> {
  return { sso_username_autolink: v.on, ...(v.provider ? { identity_provider: v.provider } : {}) };
}

/**
 * (P6-PING-4, D-519(e)) "Recognise people by their sign-in username", the same on every chat platform: the switch, the
 * sign-in service when there are several, and the warning, which is always visible. Turning it on asks first, with the
 * warning in the question; turning it off does not.
 */
export function SsoSettings({
  id,
  platform,
  server,
  tracker,
  orgName,
  everyOrganization = false,
  value,
  seen,
  disabled = false,
  onChange,
}: {
  id: string;
  /** The platform's name ("GitLab", "Mattermost"). */
  platform: string;
  /** The server the warning names. */
  server: string;
  tracker: boolean;
  orgName?: string;
  /** (P6-ICH-3) A connection of the instance admins: the choice applies to every organization that uses it. */
  everyOrganization?: boolean;
  value: SsoValue;
  /** `false` while the switch is on and no member has a username from the sign-in service. */
  seen?: boolean;
  disabled?: boolean;
  onChange: (v: SsoValue) => void;
}) {
  const providers = useInstance().data?.oidc_providers ?? [];
  const provider = value.provider || providers[0]?.id || "";
  const [asking, setAsking] = useState(false);
  return (
    <div className="space-y-2">
      <SwitchField
        id={`${id}-sso`}
        label="Recognise people by their sign-in username"
        hint={ssoHelpText(platform)}
        checked={value.on}
        disabled={disabled || (!value.on && !provider)}
        onChange={(on) => (on ? setAsking(true) : onChange({ on: false, provider }))}
      />
      {providers.length > 1 ? (
        <Field id={`${id}-provider`} label="Sign-in service" className="max-w-xs">
          <Select
            id={`${id}-provider`}
            value={provider}
            disabled={disabled}
            onChange={(p) => onChange({ on: value.on, provider: p })}
            options={providers.map((p) => ({ value: p.id, label: p.display_name }))}
          />
        </Field>
      ) : null}
      <Notice tone="pending">{ssoWarningText(server)}</Notice>
      {everyOrganization ? <p className="text-sm text-ink-2">{everyOrganizationText(server)}</p> : null}
      {!value.on ? <p className="text-sm text-ink-2">{ssoWithoutText(tracker)}</p> : null}
      {value.on && seen === false ? (
        <p role="status" className="text-sm text-pending-ink">
          No member of {everyOrganization ? `an organization that uses ${server}` : (orgName ?? "this organization")} has a username
          from this sign-in service yet.
        </p>
      ) : null}
      <ConfirmDialog
        open={asking}
        onOpenChange={setAsking}
        title="Recognise people by their sign-in username?"
        description={everyOrganization ? `${ssoWarningText(server)} ${everyOrganizationText(server)}` : ssoWarningText(server)}
        confirmLabel="Turn on"
        onConfirm={() => {
          setAsking(false);
          onChange({ on: true, provider });
        }}
      />
    </div>
  );
}
