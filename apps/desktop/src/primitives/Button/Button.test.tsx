import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axe } from "jest-axe";
import { Plus } from "lucide-react";
import { describe, expect, it, vi } from "vitest";
import { Button } from "./Button";

describe("Button", () => {
  it("renders an enabled button by default", () => {
    render(<Button>Action</Button>);
    const button = screen.getByRole("button", { name: "Action" });
    expect(button).toBeEnabled();
    expect(button).not.toHaveAttribute("aria-busy");
  });

  it("disabled: is not activable", async () => {
    const onClick = vi.fn();
    const user = userEvent.setup();
    render(
      <Button disabled onClick={onClick}>
        Action
      </Button>,
    );
    const button = screen.getByRole("button", { name: "Action" });
    expect(button).toBeDisabled();
    await user.click(button);
    expect(onClick).not.toHaveBeenCalled();
  });

  it("loading: marks busy, disables interaction and keeps a label", async () => {
    const onClick = vi.fn();
    const user = userEvent.setup();
    render(
      <Button loading onClick={onClick}>
        Starting
      </Button>,
    );
    const button = screen.getByRole("button", { name: "Starting" });
    expect(button).toHaveAttribute("aria-busy", "true");
    expect(button).toBeDisabled();
    await user.click(button);
    expect(onClick).not.toHaveBeenCalled();
  });

  it("focus: is reachable by keyboard", async () => {
    const user = userEvent.setup();
    render(<Button>Action</Button>);
    await user.tab();
    expect(screen.getByRole("button", { name: "Action" })).toHaveFocus();
  });

  it("icon-only: exposes an accessible name", async () => {
    render(
      <Button aria-label="Add item" startIcon={<Plus size={14} />} />,
    );
    const button = screen.getByRole("button", { name: "Add item" });
    expect(await axe(button)).toHaveNoViolations();
  });
});
