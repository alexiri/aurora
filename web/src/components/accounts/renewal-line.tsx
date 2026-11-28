import { formatDay } from "@/lib/format-date";
import type { BackedPresence, TokenState } from "@/lib/channels";

const REASONS: Record<string, string> = {
  not_supported: "This server doesn't let a token renew itself.",
  refused: "This server doesn't let a token renew itself.",
  missing_scope: "The token needs the api scope to renew itself.",
  failed: "The last renewal failed.",
};

/** What the token's state says (`14 §14`): the line, and the reason it will not renew by itself. */
function words(t: TokenState): { line: string; reason?: string; urgent?: boolean } | null {
  if (t.renewal_reason === "unsaved_rotation") {
    return { line: "A new token couldn't be saved. Paste a new token now.", urgent: true };
  }
  if (t.renewal === "automatic") {
    return { line: t.renews_at ? `Renewed automatically, next on ${formatDay(t.renews_at)}` : "Renewed automatically" };
  }
  if (t.renewal_reason === "no_expiry") return { line: "Never expires" };
  const reason = t.renewal_reason ? REASONS[t.renewal_reason] : undefined;
  if (t.expires_at) return { line: `Expires on ${formatDay(t.expires_at)}; renew it by pasting a new token`, reason };
  return reason ? { line: reason } : null;
}

/** How an account's token renews, and who answers tags with it. Nothing for an account no connector ever reported on. */
export function RenewalLine({ token, backs = [] }: { token: TokenState | null | undefined; backs?: BackedPresence[] }) {
  const said = token ? words(token) : null;
  if (!said && backs.length === 0) return null;
  return (
    <div className="space-y-0.5">
      {said ? (
        <div data-testid="account-renewal-line" className="text-sm">
          <p className={said.urgent ? "font-medium text-danger-ink" : "text-ink-2"}>{said.line}</p>
          {said.reason ? <p className="text-muted">{said.reason}</p> : null}
        </div>
      ) : null}
      {backs.map((b) => (
        <p key={b.id} className="break-words text-sm text-ink-2">
          Used by {b.agent.name} to answer tags on {b.integration_label}
        </p>
      ))}
    </div>
  );
}
