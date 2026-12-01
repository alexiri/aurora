"use client";

import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { AccessChoice } from "@/components/accounts/access-choice";
import { Button } from "@/components/ui/button";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { safeHref } from "@/components/ui/markdown";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { SecretInput } from "@/components/ui/secret-input";
import { Select } from "@/components/ui/select";
import { Stepper } from "@/components/ui/stepper";
import { LEVEL_ORDER } from "@/lib/accounts";
import { accountKeys, type Level } from "@/lib/api/accounts";
import { attentionKeys } from "@/lib/api/attention";
import { attachTrackerPresence, channelKeys, invalidateChatSummaries, probePresence, type PresenceOption } from "@/lib/api/channels";
import { formFields } from "@/lib/api/connectors";
import type { components } from "@/lib/api/schema";
import { attachErrorText, tokenHint, type AttachContext } from "@/lib/channels";

import { ProjectPicker, projectsOf } from "./project-picker";
import { channelError } from "./shared";

type Step = "account" | "projects" | "access";
type Probe = components["schemas"]["PresenceProbe"];
type Source = "token" | "existing";

/** Whether the platform's setup asks which projects to listen in (a field whose choices come from Check). */
export const asksProjects = (presence_setup: unknown): boolean =>
  formFields((presence_setup as { dedicated?: unknown } | null)?.dedicated).some((f) => f.name === "projects");

const scopeWords = (s: string) => (s === "organization" ? "Shared by your organization" : "This workspace");

/**
 * (P6-PING-4, `14 §14`, C-1185) Connect an agent's own tracker account: the account (a pasted token or an existing
 * account, then **Check**), the projects (where the platform asks), what the agent may also do with the account, and
 * **Connect**. A pasted token lives in this component's state only: it goes into the probe and the attach request,
 * never into the query cache, storage or the address, and goes with the component when the dialog closes.
 */
export function TrackerAttachDialog({
  agentId,
  agentName,
  workspaceName,
  option,
  onClose,
}: {
  agentId: string;
  agentName: string;
  workspaceName: string;
  option: PresenceOption;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  const connection = option.connection!;
  const candidates = connection.candidates;
  const wantsProjects = asksProjects(option.presence_setup);
  const platform = option.connector_name;
  const host = option.tenant_label;
  const hint = tokenHint(connection.app_id, host);
  const tokenPage = hint.href ? safeHref(hint.href) : null;

  const [step, setStep] = useState<Step>("account");
  const [source, setSource] = useState<Source>("token");
  const [token, setToken] = useState("");
  const [existing, setExisting] = useState("");
  const [probe, setProbe] = useState<Probe | null>(null);
  const [projects, setProjects] = useState<string[]>([]);
  const [level, setLevel] = useState<Level | null>(null);
  const [busy, setBusy] = useState<"check" | "connect" | null>(null);
  const [error, setError] = useState<unknown>(null);

  // The tracker account Check read: an account's name on the platform, not an Aurora person's.
  const read = probe ? { handle: probe.account.handle.replace(/^@/, ""), name: probe.account.display_name } : null;
  const picked = source === "existing" ? candidates.find((c) => c.id === existing) : undefined;
  const input = source === "token" ? (token.trim() ? { token: token.trim() } : null) : existing ? { connection_id: existing } : null;
  const steps = [
    { id: "account", label: "Account" },
    ...(wantsProjects ? [{ id: "projects", label: "Projects" }] : []),
    { id: "access", label: "Access" },
  ];

  /** The account changed: what Check said no longer applies. */
  function changed() {
    setProbe(null);
    setProjects([]);
    setError(null);
  }

  async function check() {
    if (!input) return;
    setBusy("check");
    setError(null);
    try {
      setProbe(await probePresence(agentId, { integration_id: option.integration_id, connection: input }));
    } catch (e) {
      setError(e);
    } finally {
      setBusy(null);
    }
  }

  async function connect() {
    if (!input) return;
    setBusy("connect");
    setError(null);
    try {
      await attachTrackerPresence(agentId, {
        integration_id: option.integration_id,
        mode: "dedicated",
        connection: input,
        ...(level ? { grant: { level } } : {}),
        ...(wantsProjects ? { setup: { projects } as never } : {}),
      });
      setToken("");
      await Promise.all([
        qc.invalidateQueries({ queryKey: channelKeys.presences(agentId) }),
        qc.invalidateQueries({ queryKey: channelKeys.presenceOptions(agentId) }),
        invalidateChatSummaries(qc),
        qc.invalidateQueries({ queryKey: accountKeys.all }),
        qc.invalidateQueries({ queryKey: attentionKeys.all }),
        qc.invalidateQueries({ queryKey: ["app-access", agentId] }),
      ]);
      onClose();
    } catch (e) {
      setError(e);
      setBusy(null);
    }
  }

  const context: AttachContext = {
    agent: agentName,
    workspace: workspaceName,
    platform,
    host,
    checked: probe?.account.handle,
    picked: picked?.account,
  };
  const said = (e: unknown) => attachErrorText(e, context) ?? channelError(e);
  /** The server's search of a cut project list: the same probe, with the text to search for. */
  const searchProjects = async (text: string) =>
    projectsOf(await probePresence(agentId, { integration_id: option.integration_id, connection: input!, choices_query: { projects: text } }));

  const next = () => setStep(step === "account" && wantsProjects ? "projects" : "access");
  const back = () => {
    setError(null);
    setStep(step === "access" && wantsProjects ? "projects" : "account");
  };

  return (
    <Dialog open onOpenChange={(o) => !o && busy !== "connect" && onClose()}>
      <DialogContent
        size="md"
        title={`Connect ${agentName}'s ${platform} account`}
        header={<Stepper steps={steps} current={step} className="mt-3" />}
        data-testid="tracker-attach"
      >
        <div className="space-y-4">
          {step === "account" ? (
            <div className="space-y-4" data-testid="tracker-attach-account">
              <p className="text-sm text-ink-2">
                Use a {platform} account that belongs to {agentName}, not your own: everything tagged to it reaches {agentName}.
              </p>
              {candidates.length > 0 ? (
                <ChoiceCards<Source>
                  legend="Which account?"
                  legendHidden
                  value={source}
                  onChange={(v) => {
                    setSource(v);
                    setToken("");
                    setExisting("");
                    changed();
                  }}
                  options={[
                    { value: "token", label: "Paste a token", description: "A token of the agent's own account." },
                    { value: "existing", label: "Use an existing account", description: "An account already connected to this server." },
                  ]}
                />
              ) : null}
              {source === "token" ? (
                <div className="space-y-2">
                  <p className="text-sm text-ink-2">
                    {hint.text}
                    {tokenPage ? (
                      <>
                        {" "}
                        <a href={tokenPage} target="_blank" rel="noopener noreferrer" className="text-link underline">
                          Open the token page
                        </a>
                      </>
                    ) : null}
                  </p>
                  <Field id="tracker-token" label="Token">
                    <SecretInput
                      id="tracker-token"
                      revealLabel="token"
                      value={token}
                      onChange={(v) => {
                        setToken(v);
                        changed();
                      }}
                    />
                  </Field>
                </div>
              ) : (
                <Field id="tracker-existing" label="Account">
                  <Select
                    id="tracker-existing"
                    value={existing}
                    placeholder="Select…"
                    onChange={(v) => {
                      setExisting(v);
                      changed();
                    }}
                    options={candidates.map((c) => ({
                      value: c.id,
                      label: `${c.label}${c.account ? ` · @${c.account.replace(/^@/, "")}` : ""} · ${scopeWords(c.scope)}`,
                    }))}
                  />
                </Field>
              )}
              {read ? (
                <Notice tone="accent" role="status">
                  This is @{read.handle} ({read.name}).
                </Notice>
              ) : null}
              {probe?.warnings.map((w) => (
                <Notice key={w} tone="pending" role="status">
                  {w}
                </Notice>
              ))}
              {busy === "check" ? (
                <p role="status" className="text-sm text-ink-2">
                  Checking with {platform}… this can take up to 10 seconds.
                </p>
              ) : null}
            </div>
          ) : step === "projects" ? (
            <ProjectPicker
              agentName={agentName}
              list={projectsOf(probe)}
              search={searchProjects}
              formatError={said}
              value={projects}
              onChange={setProjects}
            />
          ) : (
            <div className="space-y-3" data-testid="tracker-attach-access">
              <p className="text-sm font-medium text-ink">What may {agentName} do with this account?</p>
              <p className="text-sm text-ink-2">
                Answering tags doesn&apos;t need app access. App access lets {agentName} also use {platform} itself: read other projects,
                comment on its own, push, merge.
              </p>
              <AccessChoice
                account={{ levels: [...LEVEL_ORDER], limit: null, app: undefined, managed_by: null }}
                agentName={agentName}
                value={level}
                onChange={setLevel}
                legend={`What may ${agentName} do with this account?`}
                none={{ label: "Only answer tags", description: `${agentName} answers where it is tagged. No app access.`, onChoose: () => setLevel(null) }}
              />
            </div>
          )}
          <ErrorNotice error={error} format={said} />
          <div className="flex flex-wrap gap-2">
            {step !== "account" ? (
              <Button type="button" variant="outline" disabled={busy !== null} onClick={back}>
                Back
              </Button>
            ) : null}
            {step === "account" ? (
              <>
                <Button type="button" variant="outline" disabled={!input || busy !== null} onClick={() => void check()}>
                  {busy === "check" ? "Checking…" : "Check"}
                </Button>
                <Button type="button" disabled={!probe || busy !== null} onClick={next}>
                  Next
                </Button>
              </>
            ) : step === "projects" ? (
              <Button type="button" onClick={next}>
                Next
              </Button>
            ) : (
              <Button type="button" size="lg" disabled={busy !== null} onClick={() => void connect()}>
                {busy === "connect" ? "Connecting…" : "Connect"}
              </Button>
            )}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
