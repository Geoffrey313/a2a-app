import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { Select } from "./Select";

const options = [
  { value: "single", label: "Single review" },
  { value: "multi", label: "Multi review" },
];

describe("Select", () => {
  it("renders options and selects a value", async () => {
    const user = userEvent.setup();
    render(<Select label="Review mode" options={options} />);
    const select = screen.getByLabelText("Review mode");
    await user.selectOptions(select, "multi");
    expect(select).toHaveValue("multi");
  });

  it("disabled: cannot be changed", () => {
    render(<Select label="Review mode" options={options} disabled />);
    expect(screen.getByLabelText("Review mode")).toBeDisabled();
  });

  it("loading: is busy and disabled", () => {
    render(<Select label="Review mode" options={options} loading />);
    const select = screen.getByLabelText("Review mode");
    expect(select).toHaveAttribute("aria-busy", "true");
    expect(select).toBeDisabled();
  });

  it("focus: is reachable by keyboard", async () => {
    const user = userEvent.setup();
    render(<Select label="Review mode" options={options} />);
    await user.tab();
    expect(screen.getByLabelText("Review mode")).toHaveFocus();
  });
});
