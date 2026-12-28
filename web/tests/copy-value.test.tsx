import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { CopyValue } from "@/components/ui/copy-value";

// P5-UX-13 (C-942): the shared CopyValue primitive: label, value, Copy; "Copied" on success, a plain sentence when the
// browser refuses; a long value wraps inside the row instead of scrolling the page.

function clipboard(writeText: (t: string) => Promise<void> | undefined) {
  vi.stubGlobal("navigator", { clipboard: { writeText } });
}

describe("CopyValue", () => {
  it("shows the label and value and copies the value", async () => {
    const writeText = vi.fn(async () => {});
    clipboard(writeText);
    render(<CopyValue label="External id" value="org_7f3a" hint="Not a secret." />);
    expect(screen.getByText("External id")).toBeInTheDocument();
    expect(screen.getByTestId("copy-value-text")).toHaveTextContent("org_7f3a");
    expect(screen.getByText("Not a secret.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Copy External id" }));
    expect(writeText).toHaveBeenCalledWith("org_7f3a");
    await waitFor(() => expect(screen.getByRole("button", { name: "Copy External id" })).toHaveTextContent("Copied"));
  });

  it("says so when the browser refuses to copy", async () => {
    clipboard(async () => {
      throw new Error("denied");
    });
    render(<CopyValue label="Callback URL" value="https://aurora.example/v1/oauth/callback" />);
    fireEvent.click(screen.getByRole("button", { name: "Copy Callback URL" }));
    expect(await screen.findByText("Your browser blocked copying; select the text instead.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy Callback URL" })).toHaveTextContent("Copy");
  });

  it("says so when there is no clipboard at all", () => {
    clipboard(() => undefined);
    render(<CopyValue label="Callback URL" value="https://aurora.example/cb" />);
    fireEvent.click(screen.getByRole("button", { name: "Copy Callback URL" }));
    expect(screen.getByText("Your browser blocked copying; select the text instead.")).toBeInTheDocument();
  });
});
