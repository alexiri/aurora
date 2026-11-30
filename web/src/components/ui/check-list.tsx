"use client";

import { useState, type ReactNode } from "react";

import { Field, inputClass } from "./field";
import { matchesFilter } from "./picker-filter";

export interface CheckListOption {
  value: string;
  label: string;
}

/**
 * A searchable multi-select: a search field over a scrolling list of checkboxes (the projects a tracker account listens
 * in, the organizations a chat platform is connected for). `max` stops further choices once that many are chosen;
 * `locked` values are always chosen and cannot be taken out (they are not part of `value`'s changes). `status` is a
 * polite line under the search ("2 of 50 chosen").
 */
export function CheckList({
  id,
  searchLabel,
  options,
  value,
  onChange,
  locked = [],
  max,
  status,
  emptyText,
  noMatchText,
}: {
  /** The id of the search field. */
  id: string;
  searchLabel: string;
  options: CheckListOption[];
  value: string[];
  onChange: (value: string[]) => void;
  locked?: string[];
  max?: number;
  status?: ReactNode;
  emptyText: string;
  noMatchText: string;
}) {
  const [query, setQuery] = useState("");
  const shown = options.filter((o) => matchesFilter(query, o.label, o.value));
  const full = max !== undefined && value.length >= max;
  return (
    <div className="min-w-0 space-y-3">
      <Field id={id} label={searchLabel}>
        <input id={id} type="search" className={inputClass} autoComplete="off" value={query} onChange={(e) => setQuery(e.target.value)} />
      </Field>
      {status ? (
        <p role="status" className="text-xs text-muted">
          {status}
        </p>
      ) : null}
      {options.length === 0 ? (
        <p className="text-sm text-muted">{emptyText}</p>
      ) : shown.length === 0 ? (
        <p className="text-sm text-muted">{noMatchText}</p>
      ) : (
        <ul className="max-h-60 space-y-1 overflow-y-auto rounded-control border border-line p-2">
          {shown.map((o) => {
            const fixed = locked.includes(o.value);
            const on = fixed || value.includes(o.value);
            return (
              <li key={o.value}>
                <label className="flex min-h-9 items-center gap-2.5 text-sm text-ink">
                  <input
                    type="checkbox"
                    className="size-4 shrink-0 accent-accent"
                    checked={on}
                    disabled={fixed || (!on && full)}
                    onChange={(e) => onChange(e.target.checked ? [...value, o.value] : value.filter((v) => v !== o.value))}
                  />
                  <span className="min-w-0 break-words">{o.label}</span>
                </label>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
