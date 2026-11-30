"use client";

import { ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import { ItemList, ListRow } from "@/components/ui/section";
import { useDeleteUserLink, useIntegrationUserLinks, type ChannelIntegration } from "@/lib/api/channels";
import { linkMethodLabel } from "@/lib/channels";
import { personName } from "@/lib/workspace-name";

import { MutationError } from "./shared";

/**
 * The people linked on a connection, under an organization's row. `readOnly` for a connection of the instance admins:
 * the organization sees its own members' links and changes none (C-1218).
 */
export function UserLinks({ integration, readOnly = false }: { integration: ChannelIntegration; readOnly?: boolean }) {
  const q = useIntegrationUserLinks(integration.id, true);
  const del = useDeleteUserLink(integration.id);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  if (q.data.items.length === 0) return <p className="text-sm text-muted">{readOnly ? "Nobody is linked yet." : "No linked users yet."}</p>;
  const name = readOnly ? `Linked people on ${integration.tenant_label}` : `User links for ${integration.tenant_label}`;
  return (
    <div className="space-y-2">
      <ItemList aria-label={name} className="shadow-none">
        {q.data.items.map((l) => (
          <ListRow
            key={l.id}
            actions={
              readOnly ? undefined : (
                <Button variant="outline" size="sm" disabled={del.isPending} onClick={() => del.mutate(l.id)}>
                  Unlink
                </Button>
              )
            }
          >
            <span className="text-sm font-medium text-ink">{personName(l.user.display_name)}</span>
            <code className="font-mono text-xs text-ink-2">{l.platform_user_ref}</code>
            <span className="text-xs text-muted">{linkMethodLabel(l.method)}</span>
          </ListRow>
        ))}
      </ItemList>
      {q.data.truncated ? <MoreNotShown what="links" /> : null}
      <MutationError error={del.error} />
    </div>
  );
}
