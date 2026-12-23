import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { TopBar } from "./TopBar";
import { renderWithTheme } from "../../test/renderWithTheme";

describe("TopBar", () => {
  it("renders the title", () => {
    renderWithTheme(<TopBar title="Active flows" />);
    expect(screen.getByText("Active flows")).toBeInTheDocument();
  });

  it("cycles the theme through light, dark and system", async () => {
    const user = userEvent.setup();
    renderWithTheme(<TopBar title="Active flows" />, { mode: "light" });
    const toggle = screen.getByRole("button", { name: "Theme: light" });
    await user.click(toggle);
    expect(screen.getByRole("button", { name: "Theme: dark" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Theme: dark" }));
    expect(screen.getByRole("button", { name: "Theme: system" })).toBeInTheDocument();
  });

  it("opens the command palette trigger", async () => {
    const onOpenCommand = vi.fn();
    const user = userEvent.setup();
    renderWithTheme(<TopBar title="Active flows" onOpenCommand={onOpenCommand} />);
    await user.click(screen.getByRole("button", { name: /Search/ }));
    expect(onOpenCommand).toHaveBeenCalledOnce();
  });
});
