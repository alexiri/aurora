"use client";

import { ErrorState, Loading } from "@/components/states";
import { CheckList } from "@/components/ui/check-list";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import type { ServesMode } from "@/lib/api/channels";
import { useAdminOrgs } from "@/lib/api/freeze";
import { plural } from "@/lib/utils";

/** (C-1217) Who uses a connection of the instance admins: every organization, or the chosen ones. */
export interface Serving {
  serves: ServesMode;
  orgIds: string[];
}

export const EVERY_ORGANIZATION: Serving = { serves: "all", orgIds: [] };

/** The request's half: `org_ids` only with `selected`. `locked` organizations are always among them. */
export function servingBody(s: Serving, locked: string[] = []): { serves: ServesMode; org_ids?: string[] } {
  return s.serves === "all" ? { serves: "all" } : { serves: "selected", org_ids: [...new Set([...locked, ...s.orgIds])] };
}

export const servingError = (s: Serving, locked: string[] = []): string | null =>
  s.serves === "selected" && s.orgIds.length + locked.length === 0 ? "Choose at least one organization." : null;

function OrgChoice({ value, onChange, locked }: { value: string[]; onChange: (ids: string[]) => void; locked: string[] }) {
  const orgs = useAdminOrgs(false);
  if (orgs.isPending) return <Loading />;
  if (orgs.isError) return <ErrorState error={orgs.error} onRetry={() => void orgs.refetch()} />;
  const chosen = new Set([...locked, ...value]).size;
  return (
    <div className="space-y-2">
      <CheckList
        id="who-uses-search"
        searchLabel="Search organizations"
        options={orgs.data.items.map((o) => ({ value: o.id, label: o.name }))}
        value={value}
        onChange={onChange}
        locked={locked}
        status={`${plural(chosen, "organization")} chosen`}
        emptyText="There is no organization yet."
        noMatchText="No organization matches."
      />
      {orgs.data.truncated ? <MoreNotShown what="organizations" /> : null}
    </div>
  );
}

/**
 * (P6-ICH-3, `14 §15`) The **Who uses it** choice, in the connect steps, the connection's page and the promote dialog.
 * `locked` organizations stay chosen (a promoted connection keeps its organization).
 */
export function WhoUsesChoice({
  value,
  onChange,
  locked = [],
  error,
}: {
  value: Serving;
  onChange: (v: Serving) => void;
  locked?: string[];
  error?: string | null;
}) {
  return (
    <div className="space-y-3" data-testid="instance-who-uses">
      <ChoiceCards<ServesMode>
        legend="Who uses it"
        value={value.serves}
        onChange={(serves) => onChange({ ...value, serves })}
        options={[
          { value: "all", label: "Every organization", description: "Also organizations created later. An organization can switch it off for itself." },
          { value: "selected", label: "Selected organizations", description: "Only the organizations you choose." },
        ]}
      />
      {value.serves === "selected" ? (
        <OrgChoice value={value.orgIds} onChange={(orgIds) => onChange({ ...value, orgIds })} locked={locked} />
      ) : null}
      {error ? (
        <p role="alert" className="text-sm text-danger-ink">
          {error}
        </p>
      ) : null}
    </div>
  );
}
