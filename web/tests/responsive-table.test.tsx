
import { render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ResponsiveTable } from "@/components/ui/responsive-table";

interface Person {
  id: string;
  name: string;
  email: string;
  role: string;
}
const rows: Person[] = [
  { id: "1", name: "Alice Admin", email: "alice@example.test", role: "Owner" },
  { id: "2", name: "Bob Builder", email: "bob@example.test", role: "Member" },
];

describe("ResponsiveTable", () => {
  it("renders one table (a single DOM) with the title cell first, labelled meta cells and the actions cell", () => {
    render(
      <ResponsiveTable
        caption="People"
        title={{ header: "Person", cell: (p) => p.name }}
        columns={[
          { key: "email", header: "E-mail", cell: (p) => p.email },
          { key: "role", header: "Role", cell: (p) => p.role, label: false },
        ]}
        rows={rows}
        rowKey={(p) => p.id}
        actions={(p) => <button>{`More for ${p.name}`}</button>}
      />,
    );
    const table = screen.getByRole("table", { name: "People" });
    expect(table).toHaveAttribute("data-stack", "900");
    expect(screen.getAllByRole("row")).toHaveLength(3);
    const first = screen.getAllByRole("row")[1]!;
    expect(first.querySelector("[data-cell=title]")).toHaveTextContent("Alice Admin");
    expect(first.querySelector("[data-cell=actions]")).toContainElement(within(first).getByRole("button", { name: "More for Alice Admin" }));
    // Labelled on the stacked row ("E-mail alice@…"); the role is a chip without its label.
    expect(first.querySelector("[data-label='E-mail']")).toHaveTextContent("alice@example.test");
    expect(first.querySelector("[data-label='Role']")).toBeNull();
    // Nobody is rendered twice: names appear once.
    expect(screen.getAllByText("Alice Admin")).toHaveLength(1);
  });
});
