import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { AccountsStep } from "@/components/templates/new-agent/accounts-step";
import { doneSentence } from "@/components/apps/connect-journey/logic";
import type { PlanEntry } from "@/lib/api/agent-templates";
import { wrap } from "./support/render";

// (P6-GL2-4B, C-1259, 14 §17) A template that suggests a role, one that no longer fits, and the journey's Done sentence.

const ROLES = [
  { id: "reader", name: "Reader", description: "Read, change nothing.", tools: [] },
  { id: "contributor", name: "Contributor", description: "Comment and open merge requests.", tools: [] },
];
const account = (over: Record<string, unknown> = {}) => ({
  ref: { type: "connection", id: "c1" },
  kind: "app",
  name: "GitLab prod",
  scope: "workspace",
  levels: ["read", "ask", "act"],
  roles: ROLES,
  app: { app_id: "gitlab", name: "GitLab", custom_only: false },
  agents: [],
  ...over,
});
const entry = (choice: Record<string, unknown>): PlanEntry =>
  ({
    index: 0,
    required: true,
    why: "Review merge requests",
    choices: [{ app_id: "gitlab", app_name: "GitLab", available: true, level: "ask", accounts: [account()], fits: true, ...choice }],
  }) as unknown as PlanEntry;
const step = (e: PlanEntry) => wrap(<AccountsStep entries={[e]} state={{}} onChange={() => undefined} onConnect={() => undefined} />);

describe("the template's Accounts step with roles", () => {
  it("shows a suggested role with its ask choice, and no per-level cards", () => {
    step(entry({ role: "contributor" }));
    expect(screen.getByTestId("template-role")).toHaveTextContent("The template suggests Contributor, asking you before it changes anything.");
    expect(screen.getByText("Comment and open merge requests.")).toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: /Read only/ })).toBeNull();
  });

  it("a detail that no longer fits is offered as Read only, with the sentence", () => {
    step(entry({ fits: false, role: null }));
    expect(screen.getByText("This template's detailed access no longer fits GitLab; choose the access yourself.")).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Read only/ })).toBeChecked();
  });

  it("an answer without the new fields (an older API) reads as before", () => {
    step(entry({ fits: undefined, role: undefined, accounts: [account({ roles: undefined })] }));
    expect(screen.queryByTestId("template-role")).toBeNull();
    expect(screen.getByRole("radio", { name: /Ask before changes/ })).toBeChecked();
  });
});

describe("the journey's Done sentence for a role", () => {
  it("names the role and whether it asks", () => {
    const base = { agent: "Daneel", app: "GitLab", level: "ask" as const, agentChosen: true };
    expect(doneSentence({ ...base, role: { name: "Reader", ask: true, narrowest: true } })).toBe("Daneel can now read GitLab.");
    expect(doneSentence({ ...base, role: { name: "Contributor", ask: true, narrowest: false } })).toBe(
      "Daneel can now read GitLab, and asks you before each change, as a Contributor.",
    );
    expect(doneSentence({ ...base, role: { name: "Maintainer", ask: false, narrowest: false } })).toBe(
      "Daneel can now read and change GitLab without asking, as a Maintainer.",
    );
    expect(doneSentence(base)).toBe("Daneel can now read GitLab, and asks you before each change.");
  });
});
