import { useState } from "react";
import type { Meta, StoryObj } from "@storybook/react";
import { expect, userEvent, within } from "@storybook/test";
import { Button } from "../../primitives/Button/Button";
import { CommandPalette, type Command } from "./CommandPalette";

const commands: Command[] = [
  { id: "new-flow", label: "New flow", hint: "N", run: () => undefined },
  { id: "open-settings", label: "Open settings", run: () => undefined },
  { id: "toggle-theme", label: "Toggle theme", run: () => undefined },
];

const meta: Meta<typeof CommandPalette> = {
  title: "Shell/CommandPalette",
  component: CommandPalette,
};
export default meta;

type Story = StoryObj<typeof CommandPalette>;

function Demo() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button onClick={() => setOpen(true)}>Open palette (or press ⌘K / Ctrl+K)</Button>
      <CommandPalette open={open} onOpenChange={setOpen} commands={commands} />
    </>
  );
}

export const Default: Story = { render: () => <Demo /> };

function OpenDemo() {
  const [open, setOpen] = useState(true);
  return <CommandPalette open={open} onOpenChange={setOpen} commands={commands} />;
}

// Open with a query that matches nothing, left open so the recipe scans the
// empty state: it must expose a status message, not an invalid listbox child.
export const EmptyResults: Story = {
  render: () => <OpenDemo />,
  play: async () => {
    const body = within(document.body);
    const input = body.getByRole("combobox", { name: "Command" });
    await userEvent.clear(input);
    await userEvent.type(input, "zzz");
    await expect(body.queryByRole("listbox")).toBeNull();
    await expect(body.getByRole("status")).toHaveTextContent("No matching command");
  },
};
