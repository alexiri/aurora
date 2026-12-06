import { errorMessage } from "@/lib/api/errors";
import { ApiError } from "@/lib/api/client";
import type { Level } from "@/lib/api/accounts";
import type { AppDetail, ConnectMethod, ConnectPlan, ConnectRequest, SetupMethod } from "@/lib/api/apps";
import { appIsCustomOnly, buildConnectFields } from "@/lib/api/apps";
import { LEVEL_ORDER } from "@/lib/accounts";
import { safeHref } from "@/components/ui/markdown";

/**
 * The pure part of the connect journey (C-914, `14 §3`): which steps a person sees, the choices each offers, the words
 * of the Done step and of a failure, and the body of the one request that makes the account and the access.
 */

export type StepId = "app" | "agent" | "account" | "access" | "signin" | "address" | "message" | "done";

export const STEP_LABEL: Record<StepId, string> = {
  app: "App",
  agent: "Agent",
  account: "Account",
  access: "Access",
  signin: "Sign in",
  // (P5-REFINE-13, access-4) The Outgoing webhook's two connect steps replace Sign in.
  address: "Address",
  message: "Message",
  done: "Done",
};

/** What decides the steps. Everything here is known before the step it affects is reached. */
export interface JourneyShape {
  /** The app was given (a deep link, a Connect button, the Done step's other app): no App step. */
  appGiven: boolean;
  /** A fixed agent (the agent's own page): no Agent step. */
  agentFixed: boolean;
  /** The workspace has no agent to choose from: no Agent step (the account is only made). */
  noAgents: boolean;
  /** "Another website or API" was chosen. */
  website: boolean;
  /** An account of this app that the person may give exists. */
  hasExisting: boolean;
  /** The person chose "Use <name>" on the Account step. */
  useExisting: boolean;
  /** There is a choice to make: the app can change things (websites, AI keys and read-only apps have none). */
  hasChoice: boolean;
  /** No agent will be given access (the Agent step was left empty): the Access step is skipped. */
  noAgentChosen: boolean;
  /** The Outgoing webhook: Address and Message instead of Sign in (P5-REFINE-13). */
  webhook?: boolean;
  /** (P6-TPL-4 B1) An account is made for a template, not for an agent: no Agent or Access step, nothing granted. */
  accountOnly?: boolean;
}

/** The steps that apply, in order; the Done step is always last. */
export function stepsOf(s: JourneyShape): StepId[] {
  const out: StepId[] = [];
  if (!s.appGiven) out.push("app");
  if (!s.agentFixed && !s.noAgents && !s.accountOnly) out.push("agent");
  if (!s.website && s.hasExisting) out.push("account");
  if (!s.website && s.hasChoice && !s.noAgentChosen && !s.accountOnly) out.push("access");
  if (!(s.hasExisting && s.useExisting && !s.website)) {
    if (s.webhook && !s.website) out.push("address", "message");
    else out.push("signin");
  }
  out.push("done");
  return out;
}

export function nextStep(s: JourneyShape, from: StepId): StepId {
  const steps = stepsOf(s);
  const i = steps.indexOf(from);
  return steps[Math.min(i + 1, steps.length - 1)] ?? "done";
}

export function prevStep(s: JourneyShape, from: StepId): StepId | null {
  const steps = stepsOf(s);
  const i = steps.indexOf(from);
  return i > 0 ? steps[i - 1]! : null;
}

/** The three choices an app account offers a new access (`14 §2`): none for an app that cannot change anything. */
export function levelsForApp(app: Pick<AppDetail, "tools" | "app_restrictions"> & { send_only?: boolean }): Level[] {
  // (P5-REFINE-13, D-419, C-1067) A send-only app (no read tool: the Outgoing webhook) offers "ask" and "act", never "read".
  if (app.send_only) return appIsCustomOnly(app) ? ["ask"] : ["ask", "act"];
  if (!app.tools.some((t) => t.group === "write")) return [];
  return appIsCustomOnly(app) ? ["read", "ask"] : [...LEVEL_ORDER];
}

/** The Done sentences of `14 §3`, one per access. `level` is null for a website or an app with no choice. */
export function doneSentence({
  agent,
  app,
  level,
  agentChosen,
  sendOnly = false,
  role,
}: {
  agent: string;
  app: string;
  level: Level | null;
  agentChosen: boolean;
  sendOnly?: boolean;
  /** (P6-GL2-4B) A role was given: its name, whether it asks first and whether it is the narrowest (Reader). */
  role?: { name: string; ask: boolean; narrowest: boolean } | null;
}): string {
  if (!agentChosen) return `${app} is connected. No agent can use it yet.`;
  if (role) {
    if (role.narrowest) return `${agent} can now read ${app}.`;
    return role.ask
      ? `${agent} can now read ${app}, and asks you before each change, as ${/^[aeiou]/i.test(role.name) ? "an" : "a"} ${role.name}.`
      : `${agent} can now read and change ${app} without asking, as ${/^[aeiou]/i.test(role.name) ? "an" : "a"} ${role.name}.`;
  }
  // A send-only app names the account: "Dani can now send to Ops alerts, and asks you first."
  if (sendOnly && level === "ask") return `${agent} can now send to ${app}, and asks you first.`;
  if (sendOnly && level === "act") return `${agent} can now send to ${app}, and sends without asking.`;
  switch (level) {
    case "read":
      return `${agent} can now read ${app}.`;
    case "ask":
      return `${agent} can now read ${app}, and asks you before each change.`;
    case "act":
      return `${agent} can now read and change ${app} without asking.`;
    default:
      return `${agent} can now use ${app}.`;
  }
}

/**
 * (P5-POLISH-5, D-388) The title: "Give <Agent> an app" on the App step, "<App> for <Agent>" on the later steps. The
 * host is not in it (the Sign in step shows the deployment when a family has several).
 */
export function journeyTitle({ step, app, agent, website }: { step: StepId; app?: string; agent?: string; website?: boolean }): string {
  if (step === "app") return agent ? `Give ${agent} an app` : "Connect an app or website";
  const what = website ? "Website or API" : app;
  if (!what) return agent ? `Give ${agent} an app` : "Connect an app or website";
  return agent ? `${what} for ${agent}` : `Connect ${what}`;
}

/** The sign-in provider an app shares with others of its package, named for people: "Google", "Microsoft". */
export function signInProvider(app: { package_id: string; name: string; family?: { name: string } | null }): string {
  if (app.package_id.startsWith("google")) return "Google";
  if (app.package_id.startsWith("microsoft")) return "Microsoft";
  return app.family ? app.family.name : app.name;
}

/** Why an app waits for an admin, in one line (B1): what is set up, or that the sign-in is shared. An admin is a role, never a name (D-407). */
export function needsReason(needs: readonly string[] | undefined, provider: string, shared: boolean): string {
  const first = needs?.[0];
  if (first === "oauth_client") return shared ? `Same ${provider} sign-in` : `An admin needs to set up ${provider} sign-in`;
  if (first === "instance") return "An admin needs to add a server";
  return "Needs setup by an admin";
}

/** The permissions to tick on the app's token page for the chosen access: "repo (read), read:org". */
export function tickList(method: Pick<ConnectMethod, "scopes" | "scope_presets">, level: Level | null): string[] {
  const ids = level === "read" || level === null ? method.scope_presets.read : method.scope_presets.write;
  return ids.map((id) => method.scopes.find((s) => s.scope === id)?.name ?? id);
}

/**
 * (P5-POLISH-5, C-1031) The permissions to give the token for the chosen access, in the app's own words: the method's
 * `permission_hints` for that level, else the tick line of `scope_presets` (the older packages).
 */
export function permissionHints(method: Pick<ConnectMethod, "scopes" | "scope_presets" | "permission_hints">, level: Level | null): string[] {
  const id = level === "read" || level === null ? "read" : "write";
  const hinted = (method.permission_hints ?? []).find((h) => h.level === id)?.hints;
  return hinted && hinted.length > 0 ? hinted : tickList(method, level);
}

/** The scopes the request asks for at the chosen access (`scope_presets`, C-956); an Advanced edit wins. */
export function scopesFor(method: Pick<ConnectMethod, "scopes" | "scope_presets">, level: Level | null, override?: string[] | null): string[] {
  if (override) return override;
  return level === "read" || level === null ? method.scope_presets.read : method.scope_presets.write;
}

/** The suggested method of the plan, if it is one that works (C-955). */
export function suggestedMethod(plan: ConnectPlan | undefined, app: Pick<AppDetail, "connect">): { method: ConnectMethod; setup: SetupMethod } | null {
  const id = plan?.suggested_method;
  if (!plan || !id) return null;
  const setup = plan.methods.find((m) => m.id === id);
  const method = app.connect.find((m) => m.id === id);
  return setup && method && setup.ready ? { method, setup } : null;
}

export interface SubmitInput {
  workspaceId: string;
  method: ConnectMethod;
  fields: Record<string, string>;
  /** The agents given access in the same request; none = only the account is made. */
  agentIds: string[];
  /** The access; null where there is no choice (it is "read" on the wire, which allows every read the app has). */
  level: Level | null;
  /** The app can change things: without an agent the account is made read-only. */
  hasWriteTools: boolean;
  /** The Advanced edits. */
  scopesOverride?: string[] | null;
  instanceId?: string;
  clientId?: string;
  accessLevel?: string;
  /** A pasted token's scopes the person ticked by hand (FIX-136), as in the old form. */
  scopes?: string[] | null;
  /** (P5-UX-11, C-936) The organization mode: the account is for the whole organization and `level` is its limit. */
  org?: { orgId: string };
}

/** The steps of the organization's journey (C-936): no Agent step; the Access step sets the account's limit. */
export type OrgStepId = "app" | "account" | "access" | "signin" | "done";

export const ORG_STEP_LABEL: Record<OrgStepId, string> = { app: "App", account: "Account", access: "Limit", signin: "Sign in", done: "Done" };

export function orgStepsOf(s: { appGiven: boolean; hasExisting: boolean; useExisting: boolean; hasChoice: boolean }): OrgStepId[] {
  const out: OrgStepId[] = [];
  if (!s.appGiven) out.push("app");
  if (s.hasExisting) out.push("account");
  if (!(s.hasExisting && s.useExisting) && s.hasChoice) out.push("access");
  if (!(s.hasExisting && s.useExisting)) out.push("signin");
  out.push("done");
  return out;
}

/** The Done sentence of the organization's journey (`14 §3`). */
export function orgDoneSentence(app: string, org: string): string {
  return `${app} is connected for ${org}. No agent can use it yet.`;
}

/** `POST /v1/apps/{app}/connect` (C-957): the method, the fields, the scopes of the chosen level and the grant. */
export function buildJourneyConnect(i: SubmitInput): ConnectRequest {
  const fields = buildConnectFields(i.method.fields, i.fields);
  const scopes = i.scopes ?? (i.method.scopes.length > 0 ? scopesFor(i.method, i.level, i.scopesOverride) : []);
  // (C-1166) An edit is sent even when empty, so the server refuses it instead of falling back to the defaults.
  const sendScopes = scopes.length > 0 || (i.scopesOverride != null && i.method.scopes.length > 0);
  if (i.org) {
    return {
      scope: "organization",
      org_id: i.org.orgId,
      method_id: i.method.id,
      ...(Object.keys(fields).length ? { fields } : {}),
      ...(i.clientId ? { oauth_client_id: i.clientId } : {}),
      ...(i.instanceId ? { instance_id: i.instanceId } : {}),
      ...(i.accessLevel ? { access_level: i.accessLevel } : {}),
      ...(sendScopes ? { scopes } : {}),
      ...(i.hasWriteTools ? { limit: i.level ?? "read" } : {}),
    };
  }
  return {
    scope: "workspace",
    workspace_id: i.workspaceId,
    method_id: i.method.id,
    ...(Object.keys(fields).length ? { fields } : {}),
    ...(i.clientId ? { oauth_client_id: i.clientId } : {}),
    ...(i.instanceId ? { instance_id: i.instanceId } : {}),
    ...(i.accessLevel ? { access_level: i.accessLevel } : {}),
    ...(sendScopes ? { scopes } : {}),
    ...(i.agentIds.length > 0 ? { grant: { agent_ids: i.agentIds, level: i.level ?? "read" } } : i.hasWriteTools ? { access: "read" } : {}),
  };
}

/** C-958 in the journey's words: names the app, and for an unreachable one its host. */
export function connectFailure(err: unknown, app: string): string {
  if (err instanceof ApiError && err.code === "connect_probe_failed") {
    const d = (err.details ?? {}) as { cause?: unknown; host?: unknown; upstream_status?: unknown };
    if (d.cause === "rejected") return `${app} refused this token: it may be incomplete, expired or missing a permission. Create a new one and paste it here.`;
    if (d.cause === "unreachable") return `Aurora could not reach ${app}${typeof d.host === "string" ? ` (${d.host})` : ""}. Check the address, then try again.`;
    if (d.cause === "unexpected") return `${app} answered with an unexpected error${d.upstream_status != null ? ` (${String(d.upstream_status)})` : ""}. Try again in a moment.`;
  }
  if (err instanceof TypeError) return "Aurora could not be reached. Check your connection, then try again.";
  return errorMessage(err);
}

/** The host of what a person typed as a website: "https://api.example.com/v1" or "api.example.com" → "api.example.com". */
export function hostOf(input: string): string {
  const t = input.trim();
  if (!t) return "";
  try {
    return new URL(t.includes("://") ? t : `https://${t}`).host;
  } catch {
    return t;
  }
}

/** The site a token is made on, for "Paste a token from …": the token field's own page (github.com), not the connect note's docs page. */
export function tokenSite(app: Pick<AppDetail, "connect_note">, method: Pick<ConnectMethod, "fields">): string {
  const own = method.fields.find((f) => f.help_url)?.help_url;
  return hostOf(own ?? tokenPage(app, method) ?? "");
}

/** The app's token page as a button's `href`: the app's note link, else the first field's help link. */
export function tokenPage(app: Pick<AppDetail, "connect_note">, method: Pick<ConnectMethod, "fields">): string | null {
  const url = app.connect_note?.url ?? method.fields.find((f) => f.help_url)?.help_url ?? null;
  return url ? safeHref(url) : null;
}
