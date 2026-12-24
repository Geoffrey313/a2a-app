import { useState } from "react";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { CommandPalette, type Command } from "./CommandPalette";

function makeCommands(run: (id: string) => void): Command[] {
  return [
    { id: "new-flow", label: "New flow", run: () => run("new-flow") },
    { id: "open-settings", label: "Open settings", run: () => run("open-settings") },
    { id: "toggle-theme", label: "Toggle theme", run: () => run("toggle-theme") },
  ];
}

function Harness({ onRun }: { onRun: (id: string) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Open palette
      </button>
      <CommandPalette open={open} onOpenChange={setOpen} commands={makeCommands(onRun)} />
    </>
  );
}

describe("CommandPalette", () => {
  it("opens with Cmd/Ctrl+K and focuses the input", async () => {
    const user = userEvent.setup();
    render(<Harness onRun={() => undefined} />);
    await user.keyboard("{Control>}k{/Control}");
    const input = await screen.findByRole("combobox", { name: "Command" });
    await waitFor(() => expect(input).toHaveFocus());
  });

  it("navigates with arrows and runs with Enter", async () => {
    const onRun = vi.fn();
    const user = userEvent.setup();
    render(<Harness onRun={onRun} />);
    await user.keyboard("{Control>}k{/Control}");
    await screen.findByRole("combobox", { name: "Command" });
    await user.keyboard("{ArrowDown}{Enter}");
    expect(onRun).toHaveBeenCalledWith("open-settings");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("filters the command list by query", async () => {
    const onRun = vi.fn();
    const user = userEvent.setup();
    render(<Harness onRun={onRun} />);
    await user.keyboard("{Control>}k{/Control}");
    const input = await screen.findByRole("combobox", { name: "Command" });
    await user.type(input, "toggle");
    expect(screen.getByRole("option", { name: /Toggle theme/ })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /Open settings/ })).not.toBeInTheDocument();
    await user.keyboard("{Enter}");
    expect(onRun).toHaveBeenCalledWith("toggle-theme");
  });

  it("closes on Escape and restores focus to the trigger", async () => {
    const user = userEvent.setup();
    render(<Harness onRun={() => undefined} />);
    const trigger = screen.getByRole("button", { name: "Open palette" });
    trigger.focus();
    await user.keyboard("{Control>}k{/Control}");
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
  });
});
