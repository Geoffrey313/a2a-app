import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { StatusIndicator } from "./StatusIndicator";

describe("StatusIndicator", () => {
  it("always shows the status text, not color alone", () => {
    render(<StatusIndicator status="verified" label="Verified" />);
    expect(screen.getByText("Verified")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveAttribute("data-tone", "green");
  });

  it("is passive with no tab stop", () => {
    render(<StatusIndicator status="active" label="Running" />);
    expect(screen.getByRole("status")).not.toHaveAttribute("tabindex");
  });

  it("loading: marks the indicator busy while keeping its label", () => {
    render(<StatusIndicator status="waiting" label="Starting" loading />);
    expect(screen.getByRole("status")).toHaveAttribute("aria-busy", "true");
    expect(screen.getByText("Starting")).toBeInTheDocument();
  });

  it("disabled: exposes the muted variant", () => {
    render(<StatusIndicator status="idle" label="Idle" disabled />);
    expect(screen.getByRole("status")).toHaveAttribute("data-disabled", "true");
  });
});
