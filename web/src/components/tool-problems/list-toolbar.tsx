"use client";

import { useEffect, useRef, useState } from "react";

import { CheckboxField } from "@/components/ui/form";
import { inputClass } from "@/components/ui/field";
import { FilterChip } from "@/components/ui/filter-chip";
import { Select } from "@/components/ui/select";
import { useApps } from "@/lib/api/apps";
import { label, TOOL_PROBLEM_BADGE, TOOL_TARGET_KIND } from "@/lib/labels";

import { BADGES, KINDS, SORTS, type ListView } from "./filters";

const SEARCH_LABEL = "Search titles and targets";
const SEARCH_WAIT_MS = 300;
const QUIET_LABEL = "Include problems with no report in 60 days";
const QUIET_CHIP = "Include quiet";
const KNOWN_LABEL = "Has a known issue";

type SetView = (change: Partial<ListView>, mode?: "push" | "replace") => void;

/** The search field: it follows the address (Back, a bookmark) and writes it once the person stops typing. */
function SearchField({ value, set }: { value: string; set: SetView }) {
  const [text, setText] = useState(value);
  const [seen, setSeen] = useState(value);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  if (value !== seen) {
    setSeen(value);
    if (value !== text.trim()) setText(value);
  }
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  return (
    <input
      type="search"
      aria-label={SEARCH_LABEL}
      placeholder={SEARCH_LABEL}
      maxLength={100}
      className={inputClass}
      value={text}
      onChange={(e) => {
        const next = e.target.value;
        setText(next);
        if (timer.current) clearTimeout(timer.current);
        timer.current = setTimeout(() => set({ q: next.trim() }, "replace"), SEARCH_WAIT_MS);
      }}
    />
  );
}

/** The apps, and the packages that hold more than one, as the "App or package" choices. */
function useAppOptions() {
  const q = useApps(undefined);
  const items = q.data?.items ?? [];
  const apps = items.map((a) => ({ value: `app:${a.app_id}`, label: a.name }));
  const byPackage = new Map<string, number>();
  for (const a of items) byPackage.set(a.package_id, (byPackage.get(a.package_id) ?? 0) + 1);
  const packages = [...byPackage].filter(([, count]) => count > 1).map(([id]) => ({ value: `package:${id}`, label: `Package ${id}` }));
  return [...apps, ...packages];
}

/** Search, sort and the filters, with a chip for each filter that is on. */
export function ListToolbar({ view, set }: { view: ListView; set: SetView }) {
  const appOptions = useAppOptions();
  const chosen = view.app ? `app:${view.app}` : view.package ? `package:${view.package}` : "";
  // A bookmarked app the catalogue doesn't list is still shown as chosen.
  const options = chosen && !appOptions.some((o) => o.value === chosen) ? [...appOptions, { value: chosen, label: view.app || view.package }] : appOptions;
  const nameOf = (value: string) => options.find((o) => o.value === value)?.label ?? value;
  const chips: { key: string; label: string; off: Partial<ListView> }[] = [
    ...(view.kind ? [{ key: "kind", label: label(TOOL_TARGET_KIND, view.kind), off: { kind: "" } }] : []),
    ...(chosen ? [{ key: "app", label: nameOf(chosen), off: { app: "", package: "" } }] : []),
    ...(view.badge ? [{ key: "badge", label: label(TOOL_PROBLEM_BADGE, view.badge), off: { badge: "" } }] : []),
    ...(view.known_issue ? [{ key: "known", label: KNOWN_LABEL, off: { known_issue: false } }] : []),
    ...(view.include_quiet ? [{ key: "quiet", label: QUIET_CHIP, off: { include_quiet: false } }] : []),
  ];
  return (
    <div className="space-y-3">
      <SearchField value={view.q} set={set} />
      <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
        <Select aria-label="Sort" value={view.sort} onChange={(sort) => set({ sort })} options={SORTS.map((s) => ({ value: s.value, label: `Sort: ${s.label}` }))} />
        <Select
          aria-label="Kind"
          placeholder="Any kind"
          value={view.kind}
          onChange={(kind) => set({ kind })}
          options={KINDS.map((k) => ({ value: k, label: label(TOOL_TARGET_KIND, k) }))}
        />
        <Select
          aria-label="App or package"
          placeholder="Any app or package"
          value={chosen}
          onChange={(v) => {
            const [type, ...rest] = v.split(":");
            const id = rest.join(":");
            set({ app: type === "app" ? id : "", package: type === "package" ? id : "" });
          }}
          options={options}
        />
        <Select
          aria-label="Badge"
          placeholder="Any badge"
          value={view.badge}
          onChange={(badge) => set({ badge })}
          options={BADGES.map((b) => ({ value: b, label: label(TOOL_PROBLEM_BADGE, b) }))}
        />
      </div>
      <div className="flex flex-wrap gap-x-6 gap-y-2">
        <CheckboxField id="filter-known" label={KNOWN_LABEL} checked={view.known_issue} onChange={(known_issue) => set({ known_issue })} />
        <CheckboxField id="filter-quiet" label={QUIET_LABEL} checked={view.include_quiet} onChange={(include_quiet) => set({ include_quiet })} />
      </div>
      {chips.length > 0 ? (
        <div className="flex flex-wrap gap-2">
          {chips.map((c) => (
            <FilterChip key={c.key} label={c.label} onRemove={() => set(c.off)} />
          ))}
        </div>
      ) : null}
    </div>
  );
}
