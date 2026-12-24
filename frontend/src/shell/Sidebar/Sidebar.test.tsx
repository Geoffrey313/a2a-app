import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Sidebar, type SidebarGroup } from "./Sidebar";

const groups: SidebarGroup[] = [
  { id: "main", label: "Workspace", items: [
    { id: "overview", label: "Overview" },
    { id: "flows", label: "Flows", count: 3 },
  ] },
  { id: "admin", items: [{ id: "settings", label: "Settings" }] },
];

describe("Sidebar", () => {
  it("marks the active item and exposes a single tab stop", () => {
    render(<Sidebar groups={groups} activeId="flows" />);
    const flows = screen.getByRole("button", { name: /Flows/ });
    expect(flows).toHaveAttribute("aria-current", "page");
    expect(flows).toHaveAttribute("tabindex", "0");
    expect(screen.getByRole("button", { name: "Overview" })).toHaveAttribute("tabindex", "-1");
  });

  it("moves focus between items with arrow keys", async () => {
    const user = userEvent.setup();
    render(<Sidebar groups={groups} activeId="overview" />);
    await user.tab();
    expect(screen.getByRole("button", { name: "Overview" })).toHaveFocus();
    await user.keyboard("{ArrowDown}");
    expect(screen.getByRole("button", { name: /Flows/ })).toHaveFocus();
    await user.keyboard("{ArrowUp}");
    expect(screen.getByRole("button", { name: "Overview" })).toHaveFocus();
  });

  it("calls onSelect when an item is activated", async () => {
    const onSelect = vi.fn();
    const user = userEvent.setup();
    render(<Sidebar groups={groups} activeId="overview" onSelect={onSelect} />);
    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(onSelect).toHaveBeenCalledWith("settings");
  });

  it("exposes a navigation landmark with an accessible name", () => {
    render(<Sidebar groups={groups} ariaLabel="Primary" />);
    expect(screen.getByRole("navigation", { name: "Primary" })).toBeInTheDocument();
  });
});
