"use client";

import { SettingsSectionForm, type SettingsGroup } from "@/components/admin/settings/settings-section-form";
import { ErrorState, Loading } from "@/components/states";
import { useSettingsSection } from "@/lib/api/settings";

/**
 * A settings section, or a subset of its keys, inside any page (C-971, `14` "Settings live in their topics").
 *
 * It carries the section's draft, preview, Helm locks, field errors and Save. Saving a subset sends the
 * section's whole document: the form draws every key of the section in its draft, shows only the chosen
 * ones, and the untouched keys go back with the value the server holds (see `SettingsSectionForm`).
 *
 * - `groups`: show these titled blocks (each a subset of keys); without it, the whole section.
 */
export function SettingsSectionFields({ section, groups }: { section: string; groups?: SettingsGroup[] }) {
  const q = useSettingsSection(section);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  return (
    // Re-key on the generation so the form always starts from what the server holds.
    <SettingsSectionForm key={q.data.generation} section={q.data} groups={groups} onReload={() => void q.refetch()} />
  );
}
