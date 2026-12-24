import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Card } from "./Card";

describe("Card", () => {
  it("is a passive region by default with no tab stop", () => {
    render(<Card>Body</Card>);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("interactive: focus and keyboard activation work", async () => {
    const onActivate = vi.fn();
    const user = userEvent.setup();
    render(
      <Card interactive aria-label="Open project" onActivate={onActivate}>
        Body
      </Card>,
    );
    const card = screen.getByRole("button", { name: "Open project" });
    await user.tab();
    expect(card).toHaveFocus();
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    expect(onActivate).toHaveBeenCalledTimes(2);
  });

  it("disabled: removes the tab stop and blocks activation", async () => {
    const onActivate = vi.fn();
    const user = userEvent.setup();
    render(
      <Card interactive disabled aria-label="Open project" onActivate={onActivate}>
        Body
      </Card>,
    );
    const card = screen.getByRole("button", { name: "Open project" });
    expect(card).toHaveAttribute("aria-disabled", "true");
    expect(card).toHaveAttribute("tabindex", "-1");
    await user.click(card);
    expect(onActivate).not.toHaveBeenCalled();
  });

  it("loading: marks the card busy", () => {
    render(<Card loading>Body</Card>);
    expect(screen.queryByText("Body")).not.toBeInTheDocument();
    expect(document.querySelector('[aria-busy="true"]')).toBeInTheDocument();
  });
});
