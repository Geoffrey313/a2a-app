import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { InspectorPanel } from "./InspectorPanel";

describe("InspectorPanel", () => {
  it("exposes a labelled region and title", () => {
    render(
      <InspectorPanel title="Run details">
        <p>Body</p>
      </InspectorPanel>,
    );
    expect(screen.getByRole("complementary", { name: "Inspector" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Run details" })).toBeInTheDocument();
  });

  it("exposes a focusable separator with resize bounds", () => {
    render(<InspectorPanel title="Run details">Body</InspectorPanel>);
    const separator = screen.getByRole("separator", { name: "Resize inspector" });
    expect(separator).toHaveAttribute("aria-valuemin", "322");
    expect(separator).toHaveAttribute("aria-valuemax", "360");
    expect(separator).toHaveAttribute("tabindex", "0");
  });

  it("resizes within bounds using the keyboard", async () => {
    const user = userEvent.setup();
    render(<InspectorPanel title="Run details">Body</InspectorPanel>);
    const separator = screen.getByRole("separator", { name: "Resize inspector" });
    separator.focus();
    expect(separator).toHaveAttribute("aria-valuenow", "322");
    await user.keyboard("{ArrowLeft}");
    expect(separator).toHaveAttribute("aria-valuenow", "330");
    await user.keyboard("{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}");
    expect(separator).toHaveAttribute("aria-valuenow", "360");
    await user.keyboard("{ArrowRight}");
    expect(separator).toHaveAttribute("aria-valuenow", "352");
  });

  it("calls onClose from the close control", async () => {
    const onClose = vi.fn();
    const user = userEvent.setup();
    render(
      <InspectorPanel title="Run details" onClose={onClose}>
        Body
      </InspectorPanel>,
    );
    await user.click(screen.getByRole("button", { name: "Close inspector" }));
    expect(onClose).toHaveBeenCalledOnce();
  });
});
