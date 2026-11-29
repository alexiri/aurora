"use client";

import { useState } from "react";

import { SettingsSectionForm, type SettingsGroup } from "@/components/admin/settings/settings-section-form";
import { ErrorState, Loading } from "@/components/states";
import { Card } from "@/components/ui/card";
import { Fold } from "@/components/ui/fold";
import { ErrorNotice } from "@/components/ui/notice";
import { InlineSaved, useSaveBar } from "@/components/ui/save-bar";
import { SwitchField } from "@/components/ui/switch";
import { usePatchOrg } from "@/lib/api/org";
import { useOrg } from "@/lib/api/queries";
import { useSettingsSection } from "@/lib/api/settings";

export const SECTION = "tool_problems";
export const SHARE_LABEL = "Share report text with this Aurora's administrators";
export const SHARE_HELP =
  "When it's off, they still see how many agents reported each problem, never what they wrote. Turning it on also shares the reports written while it was off.";

const GROUPS: SettingsGroup[] = [{ title: "Tool problems", keys: ["tool_problems.enabled", "tool_problems.report_retention_days"] }];

/** (C-1198, C-772) Administration's settings for tool problems, on the page itself, in a closed fold. */
export function ToolProblemSettings() {
  // A link to one of the settings (`#tool_problems.enabled`, from All settings) finds the fold open.
  const [linked] = useState(() => typeof window !== "undefined" && window.location.hash.startsWith(`#${SECTION}`));
  const [opened, setOpened] = useState(linked);
  return (
    <Fold summary="Settings" defaultOpen={linked} onToggle={(open) => open && setOpened(true)}>
      <div className="pt-3">{opened ? <SettingsBody /> : null}</div>
    </Fold>
  );
}

function SettingsBody() {
  const q = useSettingsSection(SECTION);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  return <SettingsSectionForm key={q.data.generation} section={q.data} groups={GROUPS} onReload={() => void q.refetch()} />;
}

/** (C-1198) An organization's sharing switch, for its owners and admins. */
export function SharingSwitch({ orgId }: { orgId: string }) {
  const org = useOrg(orgId);
  const update = usePatchOrg(orgId);
  const { saved, flash } = useSaveBar();
  if (!org.data || (org.data.my_role !== "owner" && org.data.my_role !== "admin")) return null;
  return (
    <Card className="space-y-2">
      <SwitchField
        id="share-tool-problems"
        label={SHARE_LABEL}
        hint={SHARE_HELP}
        checked={org.data.settings.share_tool_problems}
        disabled={update.isPending}
        onChange={(share) => update.mutate({ settings: { share_tool_problems: share } }, { onSuccess: flash })}
      />
      <InlineSaved show={saved} />
      <ErrorNotice error={update.error} />
    </Card>
  );
}
