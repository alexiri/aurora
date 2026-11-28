"use client";

import { CopyValue } from "@/components/ui/copy-value";
import { SecretOnce } from "@/components/ui/secret-once";
import type { Doorbell } from "@/lib/channels";

/**
 * (P6-PING-4, FIX-300) A server's webhook, shown once in the one-time-secret dialog. With a secret of its own the
 * address is plain and the secret is the value shown once; where the platform has no secret field the address carries
 * it, so the whole address is the secret. The opener holds the value in component state only and drops it in `onClose`.
 */
export function DoorbellDialog({
  doorbell,
  platform,
  host,
  onClose,
}: {
  doorbell: Doorbell | null;
  platform: string;
  host: string;
  onClose: () => void;
}) {
  if (!doorbell) return null;
  // The field may be null or left out: either way the address holds the secret.
  const separate = !!doorbell.secret;
  return (
    <SecretOnce
      secret={doorbell.secret ?? doorbell.url}
      size="lg"
      label={separate ? "Secret token" : "Webhook address"}
      title={`Webhook for ${host}`}
      description="Optional: a webhook makes agents answer at once instead of waiting for the next check. It is shown only this once."
      onClose={onClose}
    >
      <div className="space-y-3 text-sm text-ink-2">
        {separate ? (
          <>
            <CopyValue label="Webhook address" value={doorbell.url} />
            <p>
              In {platform}, under Settings › Webhooks, add this address and paste the value above as the secret token. Choose the comment,
              issue and merge request events.
            </p>
          </>
        ) : (
          <p>In {platform}, add a webhook with this address. This address contains a secret: treat it like a password.</p>
        )}
      </div>
    </SecretOnce>
  );
}
