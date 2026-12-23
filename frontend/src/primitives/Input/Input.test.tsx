import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { Input } from "./Input";

describe("Input", () => {
  it("binds its label and accepts typing", async () => {
    const user = userEvent.setup();
    render(<Input label="Project reference" />);
    const input = screen.getByLabelText("Project reference");
    await user.type(input, "APP-US-001");
    expect(input).toHaveValue("APP-US-001");
  });

  it("disabled: blocks typing", async () => {
    const user = userEvent.setup();
    render(<Input label="Project reference" disabled />);
    const input = screen.getByLabelText("Project reference");
    expect(input).toBeDisabled();
    await user.type(input, "x");
    expect(input).toHaveValue("");
  });

  it("loading: is busy and not editable", () => {
    render(<Input label="Project reference" loading />);
    const input = screen.getByLabelText("Project reference");
    expect(input).toHaveAttribute("aria-busy", "true");
    expect(input).toBeDisabled();
  });

  it("focus: is reachable by keyboard", async () => {
    const user = userEvent.setup();
    render(<Input label="Project reference" />);
    await user.tab();
    expect(screen.getByLabelText("Project reference")).toHaveFocus();
  });

  it("invalid: is flagged for assistive technology", () => {
    render(<Input label="Project reference" invalid />);
    expect(screen.getByLabelText("Project reference")).toHaveAttribute("aria-invalid", "true");
  });
});
