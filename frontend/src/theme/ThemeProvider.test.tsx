import { act } from "react";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { ThemeProvider } from "./ThemeProvider";
import { useTheme } from "./useTheme";
import type { ThemeMode } from "./types";
import { setPrefersDark } from "../test/setup";

function Probe() {
  const { mode, resolvedTheme, setMode } = useTheme();
  return (
    <div>
      <span data-testid="mode">{mode}</span>
      <span data-testid="resolved">{resolvedTheme}</span>
      {(["light", "dark", "system"] as ThemeMode[]).map((m) => (
        <button key={m} type="button" onClick={() => setMode(m)}>
          {m}
        </button>
      ))}
    </div>
  );
}

function theme(): string | undefined {
  return document.documentElement.dataset.theme;
}

describe("ThemeProvider", () => {
  it("applies the explicit light theme to the document element", () => {
    render(
      <ThemeProvider defaultMode="light">
        <Probe />
      </ThemeProvider>,
    );
    expect(screen.getByTestId("resolved")).toHaveTextContent("light");
    expect(theme()).toBe("light");
  });

  it("applies the explicit dark theme to the document element", () => {
    render(
      <ThemeProvider defaultMode="dark">
        <Probe />
      </ThemeProvider>,
    );
    expect(screen.getByTestId("resolved")).toHaveTextContent("dark");
    expect(theme()).toBe("dark");
  });

  it("resolves system mode from the OS preference", () => {
    act(() => setPrefersDark(true));
    render(
      <ThemeProvider defaultMode="system">
        <Probe />
      </ThemeProvider>,
    );
    expect(screen.getByTestId("resolved")).toHaveTextContent("dark");
    expect(theme()).toBe("dark");
  });

  it("tracks live OS preference changes while in system mode", () => {
    render(
      <ThemeProvider defaultMode="system">
        <Probe />
      </ThemeProvider>,
    );
    expect(theme()).toBe("light");
    act(() => setPrefersDark(true));
    expect(theme()).toBe("dark");
    act(() => setPrefersDark(false));
    expect(theme()).toBe("light");
  });

  it("switches theme when the user changes the mode", async () => {
    const user = userEvent.setup();
    render(
      <ThemeProvider defaultMode="light">
        <Probe />
      </ThemeProvider>,
    );
    expect(theme()).toBe("light");
    await user.click(screen.getByRole("button", { name: "dark" }));
    expect(screen.getByTestId("mode")).toHaveTextContent("dark");
    expect(theme()).toBe("dark");
  });

  it("throws when useTheme is used outside a provider", () => {
    function Orphan() {
      useTheme();
      return null;
    }
    expect(() => render(<Orphan />)).toThrow(/ThemeProvider/);
  });
});
