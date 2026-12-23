import { useState } from "react";
import type { Meta, StoryObj } from "@storybook/react";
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
