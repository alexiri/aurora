"use client";

import Link from "next/link";
import { useEffect, useState, type FormEvent } from "react";

import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Field, inputClass } from "@/components/ui/field";
import { Notice } from "@/components/ui/notice";
import { SaveBar, useSaveBar } from "@/components/ui/save-bar";
import { Select } from "@/components/ui/select";
import { SwitchField } from "@/components/ui/switch";
import { useHarnesses, usePatchAgent } from "@/lib/api/agents";
import { ApiError } from "@/lib/api/client";
import { useModelReadiness } from "@/lib/api/credential-grants";
import { errorMessage, fieldErrors } from "@/lib/api/errors";
import { useModels, useModelsByKey } from "@/lib/api/conversations";
import { useMe, type Agent } from "@/lib/api/queries";
import { decodeSize, encodeSize, errorTarget, ROLES, SIZES_INVALID_TEXT, sizeRefusalText, type Role, type SizeChoice } from "@/lib/model-roles";
import { adminRoutes } from "@/lib/routes";
import { Altitude } from "@/components/ui/altitude";

import { AvatarField } from "./avatar-field";
import { READINESS_WARNING_COPY, sizeProblemText, unlistedSizeText, unusableWords } from "./model-readiness";
import { ModelRolesFields, type RoleDraft, type RoleFieldErrors } from "./model-roles-fields";

/**
 * Behaviour › Instructions (P5-POLISH-6, C3, D-385): one card. The avatar (click it to change it) beside the Name, the
 * Instructions (the agent's brief, same data), the Model, "<Agent> may message you first" (a switch over the stored
 * proactive messaging: on is the stored Ask first or Allow, off is Off; switching on from Off stores Ask first), and a
 * collapsed **Advanced** with the harness, the model roles, Subagents use and Effort. No role warnings here (the
 * endpoint shows them). Save appears at the bottom of the viewport only when something changed.
 */
export function InstructionsTab({
  agent,
  wsId,
  saveState,
  readOnly = false,
}: {
  agent: Agent;
  wsId: string;
  /** The "Saved" flash kept by the parent, which remounts this form with a new `key` after a save. */
  saveState?: { bar: ReturnType<typeof useSaveBar>; sig: string | null; setSig: (s: string | null) => void };
  /** Emergency read access: everything is shown, nothing can be edited, and there is no save bar. */
  readOnly?: boolean;
}) {
  const patch = usePatchAgent(wsId, agent.id);
  const isAdmin = useMe().data?.user.is_instance_admin === true;
  const [name, setName] = useState(agent.name);
  const [brief, setBrief] = useState(agent.brief);
  const [effort, setEffort] = useState(agent.effort ?? "");
  const [proactive, setProactive] = useState(agent.proactive_messaging);
  // (FIX-277) The model list and its readiness aren't asked for when nothing can be chosen (the grant covers neither).
  const models = useModels(agent.id, agent.kind === "hosted" && !readOnly);
  const initialModel = agent.model_endpoint_id && agent.model_id ? `${agent.model_endpoint_id}\u0000${agent.model_id}` : "";
  const [model, setModel] = useState(initialModel);
  const [clientErr, setClientErr] = useState("");
  const localBar = useSaveBar();
  const bar = saveState?.bar ?? localBar;
  const fe = patch.error ? fieldErrors(patch.error) : {};

  // (FIX-170) The chat's "Choose a model" link ends in `#a-model`: scroll to the Model field and focus it
  // once it can take focus (it is disabled until the model list has loaded).
  const modelReady = agent.kind === "hosted" && !!models.data?.items.length;
  useEffect(() => {
    if (!modelReady || window.location.hash !== "#a-model") return;
    const el = document.getElementById("a-model");
    el?.scrollIntoView?.({ block: "center" });
    el?.focus();
  }, [modelReady]);

  // The next turn's default model, for the Model field's label and warnings (owners only).
  const readiness = useModelReadiness(agent.id, agent.kind === "hosted" && !readOnly);
  const defaultView = readiness.data?.default ?? null;
  // (phase 5, P5-MODELS-3; P6-MIX-1, C-1207) Each size names a key and a model.
  const storedRoles = agent.model_roles ?? null;
  const storedDraft = (): RoleDraft => ({
    large: encodeSize(storedRoles?.large),
    medium: encodeSize(storedRoles?.medium),
    small: encodeSize(storedRoles?.small),
  });
  const [roles, setRoles] = useState<RoleDraft>(storedDraft);
  const [subagent, setSubagent] = useState(agent.subagent_model);

  // (phase 4, P4-HAR) The picker exists only for hosted agents and only when more than one
  // harness is enabled; the server stays authoritative (422 not enabled, 409 turn running).
  const harnesses = useHarnesses(agent.kind === "hosted");
  const options = harnesses.data?.items ?? [];
  const showPicker = agent.kind === "hosted" && options.length > 1;
  const currentHarness = agent.harness ?? harnesses.data?.default ?? "";
  const [harness, setHarness] = useState(agent.harness ?? "");
  const chosenHarness = harness || currentHarness;
  const harnessChanged = showPicker && chosenHarness !== currentHarness;
  const [confirmSwitch, setConfirmSwitch] = useState(false);
  const harnessInfo = options.find((h) => h.id === chosenHarness);
  // Only a harness that is known to map no roles hides the group; while the list loads the group stays.
  const roleless = agent.kind === "hosted" && harnessInfo !== undefined && harnessInfo.model_roles.length === 0;
  // (P6-MIX-3, C-1210) Every key's models. Nothing is asked for a program known to map no sizes; the saved default
  // model and program are in the key, since they decide which keys can serve a size.
  const byKey = useModelsByKey(
    agent.id,
    `${agent.model_endpoint_id ?? ""}\u0000${agent.model_id ?? ""}\u0000${agent.harness ?? ""}`,
    agent.kind === "hosted" && !readOnly && !roleless && (harnesses.data !== undefined || harnesses.isError),
  );
  const keyGroups = byKey.data?.groups ?? [];
  const knownKeyName = (secretId: string) =>
    keyGroups.find((g) => g.secret_id === secretId)?.key_name ?? readiness.data?.keys.find((k) => k.secret_id === secretId)?.name;
  const program = harnessInfo?.display_name ?? "the agent program";
  // A refusal is about what was sent, so its words come from the request, not from the form as it is now.
  const roleErrors = roleFieldErrors(patch.error, (role, secretId) => ({
    keyName: knownKeyName(secretId ?? patch.variables?.model_roles?.[role]?.secret_id ?? "") ?? "this key",
    program,
  }));
  // (D-385) Only a size the next turn leaves out, or whose key no longer lists its model, and only while the form still
  // holds that choice.
  const sizeProblems: Partial<Record<Role, string>> = {};
  for (const r of ROLES) {
    const level = storedRoles?.[r];
    if (!level || !defaultView || roles[r] !== encodeSize(level)) continue;
    const view = defaultView.roles[r];
    if (defaultView.roles_dropped.includes(r)) {
      const dropped = defaultView.roles_dropped_keys?.[r];
      const keyName = (dropped?.secret_id === level.secret_id ? dropped.key_name : null) ?? knownKeyName(level.secret_id);
      sizeProblems[r] = sizeProblemText(r, defaultView.roles_dropped_reasons?.[r], { keyName, model: level.model, program });
    } else if (view.warning === "role_not_served" && view.source === "agent" && view.secret_id === level.secret_id && view.model_id === level.model) {
      sizeProblems[r] = unlistedSizeText(r, { keyName: view.key_name ?? knownKeyName(level.secret_id), model: level.model });
    }
  }

  /** `model_roles` of the PATCH when a size changed: null clears, an object replaces (C-1207). */
  function rolesPatch(): { model_roles: Partial<Record<Role, SizeChoice>> | null } | null {
    if (agent.kind !== "hosted" || roleless) return null;
    const before = storedDraft();
    if (ROLES.every((r) => before[r] === roles[r])) return null;
    const next: Partial<Record<Role, SizeChoice>> = {};
    for (const r of ROLES) {
      const choice = decodeSize(roles[r]);
      if (choice) next[r] = choice;
    }
    return { model_roles: Object.keys(next).length === 0 ? null : next };
  }

  // What the form holds, so "Saved" stays only while nothing was edited after the save.
  const draftSig = JSON.stringify([name, brief, effort, proactive, model, harness, roles, subagent]);
  const [localSig, setLocalSig] = useState<string | null>(null);
  const savedSig = saveState ? saveState.sig : localSig;
  const setSavedSig = saveState ? saveState.setSig : setLocalSig;
  const dirty =
    name !== agent.name ||
    brief !== agent.brief ||
    effort !== (agent.effort ?? "") ||
    proactive !== agent.proactive_messaging ||
    model !== initialModel ||
    harnessChanged ||
    rolesPatch() !== null ||
    (agent.kind === "hosted" && !roleless && subagent !== agent.subagent_model);
  // Right after a save the agent may not be refetched yet (same draft) or the form was remounted from the new agent (clean).
  const justSaved = bar.saved && (savedSig === draftSig || !dirty);

  function discard() {
    setName(agent.name);
    setBrief(agent.brief);
    setEffort(agent.effort ?? "");
    setProactive(agent.proactive_messaging);
    setModel(initialModel);
    setHarness(agent.harness ?? "");
    setRoles(storedDraft());
    setSubagent(agent.subagent_model);
    setClientErr("");
    bar.clear();
    patch.reset();
  }

  async function save(n: string) {
    try {
      await patch.mutateAsync({
        name: n,
        brief,
        proactive_messaging: proactive,
        ...(harnessChanged ? { harness: chosenHarness } : {}),
        // "Default" is `null` (the API clears the override); omitting it would keep the old value (WEBA-1).
        effort: effort || null,
        ...(model ? { model_endpoint_id: model.split("\u0000")[0], model_id: model.split("\u0000")[1] } : {}),
        ...(rolesPatch() ?? {}),
        ...(agent.kind === "hosted" && !roleless && subagent !== agent.subagent_model ? { subagent_model: subagent } : {}),
      });
      setSavedSig(draftSig);
      bar.flash();
    } catch {
      // surfaced via patch.error
    }
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    bar.clear();
    const n = name.trim();
    if (!n || n.length > 80) return setClientErr("Name must be 1 to 80 characters.");
    setClientErr("");
    if (harnessChanged) return setConfirmSwitch(true);
    await save(n);
  }

  // Display names only (behaviour-5): no provider or endpoint suffix; raw ids stay in Technical details.
  const defaultModelName =
    (models.data?.items ?? []).find((m) => m.endpoint_id === defaultView?.endpoint_id && m.model_id === defaultView?.model_id)?.display_name ??
    defaultView?.model_id;
  const defaultModelLabel = defaultModelName ? `Workspace default · ${defaultModelName}` : "Workspace default";

  return (
    <div className="space-y-6">
      {/* (FIX-212) Fields share a line when the form itself is wide enough (`@container` + `@xl:`, 36 rem), not from a
          viewport breakpoint: beside the sidebar the form is narrow at 768 px, and fixed md:w-80 columns once made the page
          scroll 330 px sideways (agent-tabs.spec at 768 px). */}
      <form onSubmit={(e) => void submit(e)} noValidate className="@container space-y-5 rounded-card border border-line bg-surface p-4 shadow-card sm:p-5">
        {/* (FIX-212) Who it is: the picture and the name share a line from md. */}
        <div className="space-y-5 @xl:flex @xl:items-start @xl:gap-6 @xl:space-y-0">
          <div className="@xl:shrink-0">
            <AvatarField agent={agent} wsId={wsId} readOnly={readOnly} />
          </div>
          <Field id="a-name" label="Name" error={clientErr || fe.name} className="@xl:min-w-0 @xl:flex-1">
            <input id="a-name" className={inputClass} value={name} maxLength={80} readOnly={readOnly} onChange={(e) => setName(e.target.value)} />
          </Field>
        </div>
        <Field
          id="a-brief"
          label="Instructions"
          error={fe.brief}
          hint={`What ${agent.name} should do and how. It reads these before every conversation.`}>
          <textarea id="a-brief" className={`${inputClass} resize-y`} rows={14} value={brief} readOnly={readOnly} onChange={(e) => setBrief(e.target.value)} />
        </Field>
        {/* (FIX-212) How it runs: the model at a field width, the message-first switch beside it from md. */}
        <div className="space-y-5 @xl:flex @xl:items-start @xl:gap-8 @xl:space-y-0">
        <Field id="a-model" label="Model" error={roleErrors.model} hint={modelHint(agent.kind, models.data?.items.length, models.isError, agent.name)} className="@xl:w-80 @xl:shrink-0">
          <select
            id="a-model"
            className={`${inputClass} truncate`}
            title={model ? model.replace("\u0000", " / ") : defaultModelLabel}
            value={model}
            disabled={readOnly || agent.kind !== "hosted" || !models.data?.items.length}
            onChange={(e) => setModel(e.target.value)}>
            <option value="">{defaultModelLabel}</option>
            {model && !models.data?.items.some((m) => `${m.endpoint_id}\u0000${m.model_id}` === model) ? (
              <option value={model}>{model.replace("\u0000", " / ")}</option>
            ) : null}
            {(models.data?.items ?? []).map((m) => (
              <option key={`${m.endpoint_id}/${m.model_id}`} value={`${m.endpoint_id}\u0000${m.model_id}`}>
                {m.display_name ?? m.model_id}
              </option>
            ))}
          </select>
          {/* (FIX-170, C-1026) The warnings of the default selection; the option itself names the model the next turn uses
              ("Workspace default · Pong"), so the field has the one hint line (behaviour-5). */}
          {(readiness.data?.warnings ?? []).map((w) => (
            <p key={w} className="text-xs text-pending-ink" data-testid="model-warning">
              {READINESS_WARNING_COPY[w] ?? w}
            </p>
          ))}
        </Field>
        <Altitude id="agent.proactive" level="setup" promote={!!fe.proactive_messaging}>
          <SwitchField
            id="a-proactive"
            label={`${agent.name} may message you first`}
            hint="For example when a schedule finds something."
            checked={proactive !== "off"}
            onChange={(on) => setProactive(on ? (agent.proactive_messaging !== "off" ? agent.proactive_messaging : "ask") : "off")}
            disabled={readOnly}
            className="@xl:min-w-0 @xl:flex-1 @xl:pt-7"
          />
        </Altitude>
        </div>
        {fe.proactive_messaging ? (
          <p role="alert" className="text-xs text-danger-ink">
            {fe.proactive_messaging}
          </p>
        ) : null}
        {/* (P5-REFINE-3) Expert: below it the collapsed line stands in; a rejected value in here shows it anyway. */}
        <Altitude
          id="agent.roles"
          level="expert"
          label="Advanced"
          promote={!!fe.harness || !!fe.effort || hasRoleError(roleErrors)}>
          <div className="space-y-5 rounded-control border border-line px-3 py-3">
            <p className="text-sm font-medium text-ink">Advanced</p>
            <Notice role="status">Advanced is for admins and power users. Most people never need it.</Notice>
            {/* (FIX-212) Agent program and Effort share a line from md, each at its own width. */}
            <div className="space-y-5 @xl:flex @xl:items-start @xl:gap-8 @xl:space-y-0">
            <Field
              id="a-harness"
              label="Agent program"
              className="@xl:w-80 @xl:shrink-0"
              error={fe.harness}
              hint={
                showPicker ? (
                  "Changing it starts fresh sessions for every conversation of this agent."
                ) : (
                  <>
                    Your administrator chooses which programs agents can run.
                    {isAdmin ? (
                      <>
                        {" "}
                        <Link href={adminRoutes.agentPolicy("defaults")} className="underline">
                          Administration › What agents may do › Defaults
                        </Link>
                      </>
                    ) : null}
                  </>
                )
              }>
              {showPicker ? (
                <select id="a-harness" className={inputClass} value={chosenHarness} disabled={readOnly} onChange={(e) => setHarness(e.target.value)}>
                  {options.map((h) => (
                    <option key={h.id} value={h.id} disabled={!h.available && h.id !== currentHarness}>
                      {h.display_name}
                      {h.available ? "" : " (no runner offers this)"}
                    </option>
                  ))}
                </select>
              ) : (
                // Read-only text, not an input-looking box (D-374): the display name, or the id while the list loads.
                <p id="a-harness" className="text-sm text-ink">
                  {options.find((h) => h.id === (agent.harness ?? harnesses.data?.default))?.display_name ??
                    agent.harness ??
                    harnesses.data?.default ??
                    "—"}
                </p>
              )}
            </Field>
            <Field id="a-effort" label="Effort" error={fe.effort} className="@xl:w-48 @xl:shrink-0">
              <Select id="a-effort" value={effort} placeholder="Default" disabled={readOnly} onChange={setEffort} options={["low", "medium", "high", "max"].map((o) => ({ value: o, label: o }))} />
            </Field>
            </div>
            {agent.kind === "hosted" ? (
              <ModelRolesFields
                harnessName={harnessInfo?.display_name ?? "this harness"}
                roleless={roleless}
                mapped={harnessInfo?.model_roles ?? null}
                groups={keyGroups}
                listing={byKey.data ? "ready" : byKey.isError ? "failed" : "pending"}
                stored={storedDraft()}
                roles={roles}
                onRoles={setRoles}
                subagent={subagent}
                onSubagent={setSubagent}
                errors={roleErrors}
                problems={sizeProblems}
                disabled={readOnly}
              />
            ) : null}
          </div>
        </Altitude>
        {/* (P5-POLISH-6, P5-REFINE-2) The one save bar: only after a change, at the bottom of the viewport; "Saved" for two seconds. */}
        {readOnly ? null : (
          <SaveBar
            // "Saved" shows even while the agent has not been refetched yet.
            dirty={dirty && !justSaved}
            saving={patch.isPending}
            saved={justSaved}
            errorCount={Object.keys(fe).length + (clientErr ? 1 : 0) + (hasRoleError(roleErrors) ? 1 : 0)}
            error={patch.error && Object.keys(fe).length === 0 && !hasRoleError(roleErrors) ? errorMessage(patch.error) : undefined}
            onDiscard={discard}
          />
        )}
      </form>
      <ConfirmDialog
        open={confirmSwitch && !readOnly}
        onOpenChange={setConfirmSwitch}
        title="Change the agent program?"
        description="Starts fresh sessions for every conversation of this agent; the transcript is kept."
        confirmLabel="Change agent program"
        busy={patch.isPending}
        onConfirm={() => {
          setConfirmSwitch(false);
          void save(name.trim());
        }}
      />
    </div>
  );
}

function modelHint(kind: string, count: number | undefined, isError: boolean, agentName: string): string {
  if (kind !== "hosted") return "Models apply to hosted agents.";
  if (isError) return "Could not load models.";
  if (count === 0) return "Available when an AI key is given to the agent.";
  return `The model ${agentName} starts with.`;
}

/** (C-1207) The refusals of one size, each with its own sentence. */
const SIZE_CODES = ["model_level_key_unusable", "model_level_dialect_mismatch", "model_level_id_collision"];

/** (C-876, C-1207) Map a refused size or model onto the field that caused it. */
function hasRoleError(e: RoleFieldErrors & { model?: string }): boolean {
  return Boolean(e.group || e.subagent || e.model || Object.keys(e.roles).length);
}

function roleFieldErrors(
  err: unknown,
  /** The words for a refused size: its key's name (`secretId` is the one the server named, if any) and the program. */
  words: (role: Role, secretId: string | null) => { keyName: string; program: string },
): RoleFieldErrors & { model?: string } {
  const out: RoleFieldErrors & { model?: string } = { roles: {} };
  if (!(err instanceof ApiError)) return out;
  const d = (typeof err.details === "object" && err.details !== null ? err.details : {}) as Record<string, unknown>;
  if (err.code === "model_roles_invalid") {
    out.group = SIZES_INVALID_TEXT;
  } else if (SIZE_CODES.includes(err.code)) {
    const { role } = errorTarget(d.field);
    const text = role
      ? sizeRefusalText(err.code, { role, ...words(role, typeof d.secret_id === "string" ? d.secret_id : null), why: unusableWords(d.reason) })
      : null;
    if (role && text) out.roles[role] = text;
    // A refusal that names no size: the server's own message could hold an internal id, so say it plainly.
    else out.group = SIZES_INVALID_TEXT;
  } else if (err.code === "llm_model_not_allowed" || err.code === "model_id_invalid") {
    const target = errorTarget(d.field);
    const model = typeof d.model === "string" ? `${d.model} is` : "That model is";
    const text =
      err.code === "llm_model_not_allowed" ? `${model} not allowed on this endpoint.` : "That is not a valid model id.";
    if (target.role) out.roles[target.role] = text;
    else if (target.subagent) out.subagent = text;
    else out.model = text;
  }
  return out;
}
