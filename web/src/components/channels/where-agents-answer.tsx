"use client";

import { useEffect, useState, type FormEvent, type ReactNode } from "react";

import { ErrorState, Loading } from "@/components/states";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { ConfirmDialog, FormDialog } from "@/components/ui/confirm-dialog";
import { Field, inputClass } from "@/components/ui/field";
import { LockPill } from "@/components/ui/lock-pill";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { ItemList, Section } from "@/components/ui/section";
import {
  useChannelRules,
  useCreateChannelRule,
  useDeleteChannelRule,
  useRuleSpaces,
  type ChannelSpaceRule,
  type RuleEffect,
  type RuleScope,
} from "@/lib/api/channel-rules";
import { errorMessage } from "@/lib/api/errors";
import { allowLine, CARD_TITLE, channelName, LIMIT_LABEL, memberCountText, ruleErrorText } from "@/lib/channel-rules";

/** A platform connection a level's list can name. */
export interface RulePlatform {
  /** The integration id. */
  id: string;
  /** The platform's name, from the connector. */
  name: string;
  tenantLabel: string;
  /** The server accepts a new entry: the connection is active and serves this level. Entries can always be removed. */
  canAdd: boolean;
  /** An issue tracker: its spaces are projects, with no member limit. */
  tracker: boolean;
}

export type PlatformsRead = { state: "pending" } | { state: "error"; error: unknown; retry: () => void } | { state: "ready"; items: RulePlatform[] };

/**
 * (P6-CHL-3, `14 §16`, D-534) **Where agents answer**: one card for the four levels. `limit` is the level's member limit
 * field (absent where no limit applies), `platforms` the connections its lists can name. Entries of a connection that
 * isn't among them are listed too, to remove.
 */
export function WhereAgentsAnswer({
  scope,
  limit,
  platforms,
  noPlatforms = "No chat platform to list channels of yet.",
}: {
  scope: RuleScope;
  limit?: ReactNode;
  platforms: PlatformsRead;
  noPlatforms?: string;
}) {
  return (
    <div data-testid="where-agents-answer">
      <Section id="where-agents-answer" title={CARD_TITLE} card>
        <div className="space-y-6">
          {limit}
          <ChannelLists scope={scope} platforms={platforms} noPlatforms={noPlatforms} />
        </div>
      </Section>
    </div>
  );
}

/**
 * The member limit field. `stored` is the level's own value (`null`: inherit); an empty field saves `null`. The server
 * decides what is allowed: only "a whole number, at least 2" is checked here.
 */
export function LimitField({
  id,
  stored,
  hint,
  placeholder,
  saving,
  error,
  errorText,
  onSave,
  onEdit,
}: {
  id: string;
  stored: number | null;
  hint: ReactNode;
  placeholder?: string;
  saving: boolean;
  error?: unknown;
  /** The server's refusal as the field's own error, when it is about this value. */
  errorText?: string;
  /** `done` is called once the value is saved. */
  onSave: (value: number | null, done: () => void) => void;
  onEdit: () => void;
}) {
  const saved_ = stored === null ? "" : String(stored);
  const [value, setValue] = useState(saved_);
  const [base, setBase] = useState(saved_);
  const [invalid, setInvalid] = useState<string>();
  const [saved, setSaved] = useState(false);
  // A value changed elsewhere (or saved here) starts the field again from what is stored.
  if (saved_ !== base) {
    setBase(saved_);
    setValue(saved_);
  }

  function submit(e: FormEvent) {
    e.preventDefault();
    const text = value.trim();
    if (text !== "" && (!/^\d+$/.test(text) || Number(text) < 2)) return setInvalid("Enter a whole number, at least 2.");
    setInvalid(undefined);
    setSaved(false);
    onSave(text === "" ? null : Number(text), () => setSaved(true));
  }

  const fieldError = invalid ?? errorText;
  return (
    <form onSubmit={submit} noValidate className="space-y-2" data-testid="channel-limit">
      <Field id={id} label={LIMIT_LABEL} hint={hint} error={fieldError}>
        <input
          id={id}
          className={`${inputClass} max-w-48`}
          inputMode="numeric"
          autoComplete="off"
          value={value}
          placeholder={placeholder}
          onChange={(e) => {
            setValue(e.target.value);
            setInvalid(undefined);
            setSaved(false);
            onEdit();
          }}
        />
      </Field>
      {error && !errorText ? <ErrorNotice error={error} format={errorMessage} /> : null}
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" variant="outline" size="sm" disabled={saving || value.trim() === saved_}>
          {saving ? "Saving…" : "Save member limit"}
        </Button>
        {saved ? (
          <span role="status" className="text-sm text-accent-ink">
            Saved.
          </span>
        ) : null}
      </div>
    </form>
  );
}

/** A limit the installation sets: read-only, with who owns it. */
export function LockedLimit({ value, settingKey, helmKey, hint }: { value: number; settingKey: string; helmKey: string; hint: string }) {
  return (
    <div className="space-y-1" data-testid="channel-limit">
      <p className="text-sm font-medium text-ink">{LIMIT_LABEL}</p>
      <LockPill owner="Set by the installation" settingKey={settingKey} />
      <p className="text-sm text-ink">{value}</p>
      <p className="text-xs text-muted">{hint}</p>
      <p className="text-xs text-muted">
        Set in your Helm values: <code className="break-all font-mono">{helmKey}</code>
      </p>
    </div>
  );
}

interface Group {
  platform: RulePlatform;
  rules: ChannelSpaceRule[];
}

function groups(platforms: RulePlatform[], rules: ChannelSpaceRule[]): Group[] {
  const out: Group[] = platforms.map((platform) => ({ platform, rules: [] }));
  for (const rule of rules) {
    let group = out.find((g) => g.platform.id === rule.integration_id);
    if (!group) {
      // Of a connection that isn't offered any more: named by its label, and only removable.
      group = { platform: { id: rule.integration_id, name: rule.integration_label, tenantLabel: rule.integration_label, canAdd: false, tracker: false }, rules: [] };
      out.push(group);
    }
    group.rules.push(rule);
  }
  // A connection that takes no new entry shows only while it still has some.
  return out.filter((g) => g.platform.canAdd || g.rules.length > 0);
}

const heading = (p: RulePlatform): string => (p.name === p.tenantLabel ? p.name : `${p.name} · ${p.tenantLabel}`);

/** A level's lists, one per platform connection, with **Add channel** and **Remove**: the card's second part. */
export function ChannelLists({ scope, platforms, noPlatforms }: { scope: RuleScope; platforms: PlatformsRead; noPlatforms: string }) {
  const rules = useChannelRules(scope);
  const del = useDeleteChannelRule(scope);
  const [adding, setAdding] = useState<RulePlatform | null>(null);
  const [removing, setRemoving] = useState<{ rule: ChannelSpaceRule; platform: RulePlatform } | null>(null);
  if (rules.isPending || platforms.state === "pending") return <Loading />;
  if (rules.isError) return <ErrorState error={rules.error} onRetry={() => void rules.refetch()} />;
  const list = groups(platforms.state === "ready" ? platforms.items : [], rules.data.items);
  // Mid-sentence, a channel whose name isn't shown is "this private channel".
  const name = !removing ? "" : removing.rule.space_label ? channelName(removing.rule.space_label, removing.platform.tracker) : "this private channel";
  return (
    <div className="space-y-4">
      <h3 className="font-display text-base font-semibold text-ink">Channels</h3>
      {platforms.state === "error" ? <ErrorState error={platforms.error} onRetry={platforms.retry} /> : null}
      {list.length === 0 && platforms.state === "ready" ? <p className="text-sm text-ink-2">{noPlatforms}</p> : null}
      {list.map(({ platform, rules: entries }) => (
        <div key={platform.id} className="space-y-2" data-testid={`channel-list-${platform.id}`}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h4 className="min-w-0 break-words text-sm font-semibold text-ink">{heading(platform)}</h4>
            {platform.canAdd ? (
              <Button variant="outline" size="sm" aria-label={`Add channel on ${heading(platform)}`} onClick={() => setAdding(platform)}>
                Add channel
              </Button>
            ) : null}
          </div>
          {entries.some((r) => r.effect === "allow") ? <p className="text-sm text-ink-2">{allowLine(platform.name)}</p> : null}
          {entries.length === 0 ? (
            <p className="text-sm text-muted">No channels listed.</p>
          ) : (
            <ItemList aria-label={`Channel list for ${heading(platform)}`} className="shadow-none">
              {entries.map((r) => {
                const channel = channelName(r.space_label, platform.tracker);
                return (
                  <li key={r.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2 text-sm">
                    <span className="min-w-0 break-all font-medium text-ink">{channel}</span>
                    <span className="min-w-0 break-words text-ink-2">{platform.name}</span>
                    <Badge tone={r.effect === "allow" ? "accent" : "danger"}>{r.effect === "allow" ? "Allowed" : "Blocked"}</Badge>
                    <Button
                      variant="outline"
                      size="sm"
                      className="ml-auto"
                      aria-label={`Remove ${channel} from the list for ${heading(platform)}`}
                      disabled={del.isPending}
                      onClick={() => {
                        del.reset();
                        setRemoving({ rule: r, platform });
                      }}
                    >
                      Remove
                    </Button>
                  </li>
                );
              })}
            </ItemList>
          )}
        </div>
      ))}
      {rules.data.truncated ? <MoreNotShown what="channels" /> : null}
      <ErrorNotice error={del.error} format={(e) => ruleErrorText(e, "This channel")} />
      {adding ? <AddChannelDialog scope={scope} platform={adding} onClose={() => setAdding(null)} /> : null}
      <ConfirmDialog
        open={!!removing}
        onOpenChange={(o) => {
          if (!o) setRemoving(null);
        }}
        title={`Remove ${name} from the list?`}
        description={removing ? removalText(removing.rule, name, removing.platform.name) : ""}
        confirmLabel="Remove from list"
        busy={del.isPending}
        onConfirm={() => {
          if (removing) del.mutate(removing.rule.id, { onSettled: () => setRemoving(null) });
        }}
      />
    </div>
  );
}

/** What taking an entry off a list changes. */
function removalText(rule: ChannelSpaceRule, name: string, platform: string): string {
  const effect =
    rule.effect === "deny"
      ? `Agents here can answer in ${name} again, unless another rule closes it.`
      : `If the list keeps other allowed channels on ${platform}, agents here stop answering in ${name}. If this is the last one, the list stops limiting where they answer.`;
  return rule.space_kind === "private" ? `${effect} Only a member of a private channel can add it again.` : effect;
}

function useDebounced(value: string, ms: number): string {
  const [out, setOut] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setOut(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return out;
}

function AddChannelDialog({ scope, platform, onClose }: { scope: RuleScope; platform: RulePlatform; onClose: () => void }) {
  const [search, setSearch] = useState("");
  const spaces = useRuleSpaces(platform.id, useDebounced(search.trim(), 300));
  const create = useCreateChannelRule(scope);
  const [picked, setPicked] = useState("");
  // Block first: a first Allowed entry closes every other channel of the platform.
  const [effect, setEffect] = useState<RuleEffect>("deny");
  const items = spaces.data?.items ?? [];
  const space = items.find((s) => s.space_ref === picked);

  return (
    <FormDialog
      open
      onOpenChange={(o) => {
        if (!o) onClose();
      }}
      title={`Add a channel on ${platform.name}`}
      description={platform.tenantLabel}
      submitLabel="Add channel"
      submitDisabled={!space}
      busy={create.isPending}
      onSubmit={(e) => {
        e.preventDefault();
        if (space) create.mutate({ integration_id: platform.id, space_ref: space.space_ref, effect }, { onSuccess: onClose });
      }}
    >
      <Field id="rule-search" label="Search channels" hint="A private channel is listed only if your linked chat account is a member of it.">
        <input
          id="rule-search"
          type="search"
          className={inputClass}
          autoComplete="off"
          value={search}
          onChange={(e) => {
            setSearch(e.target.value);
            create.reset();
          }}
        />
      </Field>
      {spaces.isPending ? <Loading /> : null}
      <ErrorNotice error={spaces.error} format={(e) => ruleErrorText(e, "This channel")} />
      {spaces.isSuccess && items.length === 0 ? (
        <Notice tone="neutral" role="status">
          No channel matches. The bot has to be in a channel for it to be listed here.
        </Notice>
      ) : null}
      {items.length > 0 ? (
        <div className="max-h-64 overflow-y-auto pr-1">
          <ChoiceCards
            legend="Channel"
            value={picked}
            onChange={(v) => {
              setPicked(v);
              create.reset();
            }}
            options={items.map((s) => ({
              value: s.space_ref,
              label: channelName(s.label, platform.tracker),
              description: [s.kind === "private" ? "Private" : null, platform.tracker ? null : memberCountText(s.member_count)].filter(Boolean).join(" · ") || undefined,
            }))}
          />
        </div>
      ) : null}
      <ChoiceCards<RuleEffect>
        legend="What agents do there"
        value={effect}
        onChange={(v) => {
          setEffect(v);
          create.reset();
        }}
        options={[
          { value: "deny", label: "Block", description: "Agents here stay silent in it." },
          { value: "allow", label: "Allow", description: "Once a list has an allowed channel, agents here answer only in allowed channels on this platform." },
        ]}
      />
      <ErrorNotice error={create.error} format={(e) => ruleErrorText(e, channelName(space?.label, platform.tracker))} />
    </FormDialog>
  );
}
