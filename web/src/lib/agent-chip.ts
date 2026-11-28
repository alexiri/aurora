/**
 * (P5-REFINE-20; D-520) The one chip beside an agent's name, in words a person uses (never the API's `kind` value):
 * "Bring your own" for one that runs on the person's own computer, else none.
 */
export function agentChip(agent: { kind: string }): { text: string; tone: "neutral" } | null {
  if (agent.kind === "byo") return { text: "Bring your own", tone: "neutral" };
  return null;
}
