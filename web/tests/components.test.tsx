import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { CreateWorkspaceForm } from "@/components/create-workspace-form";
import { ApiError } from "@/lib/api/client";

afterEach(cleanup);

describe("CreateWorkspaceForm", () => {
  it("blocks submit on invalid input", () => {
    const onSubmit = vi.fn();
    render(<CreateWorkspaceForm onSubmit={onSubmit} pending={false} error={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    expect(screen.getByText("Name is required.")).toBeInTheDocument();
    expect(onSubmit).not.toHaveBeenCalled();
  });
  it("submits valid values", () => {
    const onSubmit = vi.fn();
    render(<CreateWorkspaceForm onSubmit={onSubmit} pending={false} error={null} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Team" } });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ name: "Team", slug: null, memory_language: "english" }));
  });
  it("shows server field and general errors", () => {
    const f = new ApiError("invalid_request", "bad", { fields: [{ path: "timezone", message: "unknown zone" }] }, 400);
    const { rerender } = render(<CreateWorkspaceForm onSubmit={vi.fn()} pending={false} error={f} />);
    expect(screen.getByText("unknown zone")).toBeInTheDocument();
    rerender(<CreateWorkspaceForm onSubmit={vi.fn()} pending={false} error={new ApiError("slug_taken", "x", null, 409)} />);
    expect(screen.getByRole("alert")).toHaveTextContent(/already in use/);
  });
});
