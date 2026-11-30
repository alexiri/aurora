/**
 * Words about chat platforms: what the product names but does not offer yet, and (P6-ICH-3, `14 §15`) a platform the
 * instance admins connected once for every organization or selected ones.
 */
import { plural } from "@/lib/utils";

/** What an organization (or all of them) has on one connection (C-1216 `usage`, C-1215 `usage_here`). */
export interface ConnectionUsage {
  presences: number;
  bindings: number;
  dm_defaults: number;
}

const COUNTED: { key: keyof ConnectionUsage; one: string; many: string }[] = [
  { key: "presences", one: "agent's connection", many: "agents' connections" },
  { key: "bindings", one: "channel", many: "channels" },
  { key: "dm_defaults", one: "person's direct-message choice", many: "people's direct-message choice" },
];

/** "4 agents' connections, 2 channels and 11 people's direct-message choice"; empty when there is nothing. */
export function usageText(u: ConnectionUsage): string {
  const parts = COUNTED.filter((c) => u[c.key] > 0).map((c) => plural(u[c.key], c.one, c.many));
  return parts.length > 1 ? `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]}` : (parts[0] ?? "");
}

export const totalUsage = (rows: ConnectionUsage[]): ConnectionUsage =>
  rows.reduce(
    (t, u) => ({ presences: t.presences + u.presences, bindings: t.bindings + u.bindings, dm_defaults: t.dm_defaults + u.dm_defaults }),
    { presences: 0, bindings: 0, dm_defaults: 0 },
  );

/** What an organization loses when it is taken out of "Who uses it". */
export const lossText = (orgName: string, u: ConnectionUsage): string =>
  `${orgName} loses ${usageText(u)}. Nothing is deleted; they come back if you add ${orgName} again.`;

export const everyOrganizationText = (label: string): string => `Applies to every organization that uses ${label}.`;

/** "Every organization", "1 organization", "3 organizations". */
export const servedSummary = (serves: "all" | "selected" | undefined, ids: string[] | undefined): string =>
  serves === "selected" ? plural(ids?.length ?? 0, "organization") : "Every organization";

export const INSTANCE_ADMINS_LINE = "Connected by your instance admins";
export const EVERY_ORGANIZATION_LINE = "Connected for every organization by your instance admins";

/** The 409 of an organization's own Connect for something the instance admins connected (`13 §5.8`). */
export const connectedByInstanceText = (label: string, offered: boolean): string =>
  offered
    ? `${label} is already connected for every organization by your instance admins.`
    : `${label} is already connected for some organizations; ask your instance admins.`;

/** Whether choices of agents span more than one organization, so each has to name its own (C-1222). */
export const spansOrganizations = (choices: { org_id?: string; org_name?: string }[]): boolean =>
  new Set(choices.map((c) => c.org_id ?? c.org_name).filter(Boolean)).size > 1;

/** "Daneel (@daneel) · Operations", with " · Acme" when the choices span organizations. */
export const agentChoiceLabel = (
  a: { name: string; handle: string; workspace_name: string; org_name?: string },
  spans: boolean,
): string => `${a.name} (@${a.handle}) · ${a.workspace_name}${spans && a.org_name ? ` · ${a.org_name}` : ""}`;

/**
 * (P5-REFINE-18 #7, admin-6) Chat platforms the product names but has no connector type for yet. The list on
 * Administration › Chat platforms shows them as "Not available yet"; a type the API lists is "Available".
 */
export const NOT_AVAILABLE_YET: { id: string; name: string }[] = [
  { id: "slack", name: "Slack" },
  { id: "teams", name: "Microsoft Teams" },
];

/** The not-available rows that the API does not already list under another name (matched by id or name, any case). */
export function notAvailableYet(listed: { type_id: string; name: string }[]): { id: string; name: string }[] {
  const seen = new Set(listed.flatMap((t) => [t.type_id.toLowerCase(), t.name.toLowerCase()]));
  return NOT_AVAILABLE_YET.filter((p) => !seen.has(p.id) && !seen.has(p.name.toLowerCase()));
}
