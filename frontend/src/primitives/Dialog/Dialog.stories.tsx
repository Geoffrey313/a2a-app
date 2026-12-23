import { useRef, useState } from "react";
import type { Meta, StoryObj } from "@storybook/react";
import { expect, userEvent, waitFor, within } from "@storybook/test";
import { Button } from "../Button/Button";
import { Dialog } from "./Dialog";

const meta: Meta<typeof Dialog> = {
  title: "Primitives/Dialog",
  component: Dialog,
};
export default meta;

type Story = StoryObj<typeof Dialog>;

const body = "The run keeps its history. This only stops further agent work.";

function DialogDemo({ loading = false }: { loading?: boolean }) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  return (
    <>
      <Button ref={triggerRef} onClick={() => setOpen(true)}>
        Open dialog
      </Button>
      <Dialog
        open={open}
        onClose={() => setOpen(false)}
        title="Cancel this run?"
        loading={loading}
        cancelLabel="Keep running"
        confirm={{ label: "Cancel run", variant: "danger", onConfirm: () => setOpen(false) }}
      >
        {body}
      </Dialog>
    </>
  );
}

export const Default: Story = { render: () => <DialogDemo /> };

// Rendered open so the recipe scans the live modal (rendered in a body portal).
export const Open: Story = {
  render: () => (
    <Dialog
      open
      onClose={() => undefined}
      title="Cancel this run?"
      cancelLabel="Keep running"
      confirm={{ label: "Cancel run", variant: "danger", onConfirm: () => undefined }}
    >
      {body}
    </Dialog>
  ),
};

// Open and loading: the confirm action is disabled, the modal is scanned open.
export const Loading: Story = {
  render: () => (
    <Dialog
      open
      loading
      onClose={() => undefined}
      title="Cancelling run"
      cancelLabel="Keep running"
      confirm={{ label: "Cancel run", variant: "danger", onConfirm: () => undefined }}
    >
      Stopping further agent work.
    </Dialog>
  ),
};

export const KeyboardFlow: Story = {
  render: () => <DialogDemo />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const trigger = canvas.getByRole("button", { name: "Open dialog" });
    await userEvent.click(trigger);
    const dialog = await waitFor(() => within(document.body).getByRole("dialog"));
    await expect(dialog).toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(within(document.body).queryByRole("dialog")).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};
