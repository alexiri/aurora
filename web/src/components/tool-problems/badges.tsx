import { AttentionChip } from "@/components/ui/attention-chip";
import { Badge } from "@/components/ui/badge";
import { label, TOOL_PROBLEM_BADGE } from "@/lib/labels";

/**
 * New (accent), Regressed (danger) and Back from ignore (amber). Amber needs the action beside it (D-384): `actionId`
 * names the control on the same row or header that answers it (the actions menu). Without one (an organization's page,
 * which cannot change a status) nothing is amber.
 */
export function ProblemBadges({ badges, actionId }: { badges: readonly string[]; actionId?: string }) {
  return (
    <>
      {badges.map((b) =>
        b === "back_from_ignore" && actionId ? (
          <AttentionChip key={b} actionId={actionId}>
            {label(TOOL_PROBLEM_BADGE, b)}
          </AttentionChip>
        ) : (
          <Badge key={b} tone={b === "regressed" ? "danger" : b === "back_from_ignore" ? "neutral" : "accent"}>
            {label(TOOL_PROBLEM_BADGE, b)}
          </Badge>
        ),
      )}
    </>
  );
}
