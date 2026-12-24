import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Badge } from "./Badge";

describe("Badge", () => {
  it("renders its status text and is passive by default", () => {
    render(<Badge tone="green">Verified</Badge>);
    expect(screen.getByText("Verified")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("disabled: exposes the dimmed variant without a remove control", () => {
    render(
      <Badge disabled onRemove={() => undefined}>
        Idle
      </Badge>,
    );
    const badge = screen.getByText("Idle").parentElement;
    expect(badge).toHaveAttribute("data-disabled", "true");
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("loading: marks the placeholder busy", () => {
    const { container } = render(<Badge loading>Active</Badge>);
    expect(container.querySelector('[aria-busy="true"]')).toBeInTheDocument();
  });

  it("focus: only interactive badges expose a focusable labelled control", async () => {
    const onRemove = vi.fn();
    const user = userEvent.setup();
    render(
      <Badge tone="neutral" onRemove={onRemove}>
        data-us-024
      </Badge>,
    );
    const remove = screen.getByRole("button", { name: "Remove" });
    await user.tab();
    expect(remove).toHaveFocus();
    await user.click(remove);
    expect(onRemove).toHaveBeenCalledOnce();
  });
});
