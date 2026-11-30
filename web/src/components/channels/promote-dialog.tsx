"use client";

import { useState } from "react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Notice } from "@/components/ui/notice";
import { usePromoteIntegration, type AlreadyBound } from "@/lib/api/channels";
import { ApiError } from "@/lib/api/client";

import { MutationError } from "./shared";
import { EVERY_ORGANIZATION, servingBody, WhoUsesChoice, type Serving } from "./who-uses";

/** An organization's connection that can become one for every organization or selected ones. */
export interface Promotable {
  id: string;
  label: string;
  org: { id: string; name: string };
}

/** (C-1219) Promote: who uses it from now on. The organization that connected it stays among them. */
export function PromoteDialog({ target, onClose, onDone }: { target: Promotable; onClose: () => void; onDone: () => void }) {
  const [serving, setServing] = useState<Serving>(EVERY_ORGANIZATION);
  const promote = usePromoteIntegration();
  return (
    <Dialog open onOpenChange={(o) => !o && !promote.isPending && onClose()}>
      <DialogContent
        size="md"
        title={`Make ${target.label} available to every organization`}
        description={`Agents, linked people and channels stay as they are. ${target.org.name}'s owners are told.`}
        data-testid="instance-promote"
        footer={
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="outline" disabled={promote.isPending} onClick={onClose}>
              Cancel
            </Button>
            <Button
              disabled={promote.isPending}
              onClick={() => promote.mutate({ id: target.id, body: servingBody(serving, [target.org.id]) }, { onSuccess: onDone })}
            >
              {promote.isPending ? "Making available…" : "Make available"}
            </Button>
          </div>
        }
      >
        <div className="space-y-3">
          <WhoUsesChoice value={serving} onChange={setServing} locked={[target.org.id]} />
          <MutationError error={promote.error} />
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** What the admin's 409 says can be promoted, or null (`details` of `tenant_already_bound`, C-1216). */
export function promotableFrom(error: unknown): Promotable | null {
  if (!(error instanceof ApiError) || error.code !== "tenant_already_bound") return null;
  const d = error.details as AlreadyBound | null;
  return d?.promotable && d.org && d.integration_id && d.tenant_label ? { id: d.integration_id, label: d.tenant_label, org: d.org } : null;
}

/** The create's refusal: an organization's connection offers to be promoted, every other error reads as usual. */
export function CreateRefused({ error, label, onPromote }: { error: unknown; label?: string; onPromote?: (target: Promotable) => void }) {
  const target = onPromote ? promotableFrom(error) : null;
  if (!target) return <MutationError error={error} label={label} />;
  return (
    <Notice tone="pending" role="alert" className="space-y-2">
      <p>
        {target.org.name} already connected {target.label}.
      </p>
      <Button type="button" size="sm" variant="outline" onClick={() => onPromote!(target)}>
        Make it available to every organization
      </Button>
    </Notice>
  );
}
