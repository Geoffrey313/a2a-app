import { useRef, useState } from "react";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { Button } from "../Button/Button";
import { Dialog } from "./Dialog";

function Harness({ loading = false }: { loading?: boolean }) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  return (
    <>
      <Button ref={triggerRef} onClick={() => setOpen(true)}>
        Open
      </Button>
      <Dialog
        open={open}
        onClose={() => setOpen(false)}
        title="Confirm"
        loading={loading}
        footer={
          <Button type="button" onClick={() => setOpen(false)}>
            Confirm
          </Button>
        }
      >
        Body
      </Dialog>
    </>
  );
}

describe("Dialog", () => {
  it("opens as a labelled modal and moves focus inside", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    await user.click(screen.getByRole("button", { name: "Open" }));
    const dialog = screen.getByRole("dialog", { name: "Confirm" });
    expect(dialog).toHaveAttribute("aria-modal", "true");
    await waitFor(() => expect(dialog).toHaveFocus());
  });

  it("closes on Escape and restores focus to the trigger", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    const trigger = screen.getByRole("button", { name: "Open" });
    await user.click(trigger);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
  });

  it("traps Tab within the dialog", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    await user.click(screen.getByRole("button", { name: "Open" }));
    const confirm = screen.getByRole("button", { name: "Confirm" });
    confirm.focus();
    await user.tab();
    expect(document.activeElement === confirm || screen.getByRole("dialog").contains(document.activeElement)).toBe(
      true,
    );
  });

  it("loading: marks the dialog busy", async () => {
    const user = userEvent.setup();
    render(<Harness loading />);
    await user.click(screen.getByRole("button", { name: "Open" }));
    expect(screen.getByRole("dialog")).toHaveAttribute("aria-busy", "true");
  });
});
