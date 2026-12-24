import { render, type RenderOptions, type RenderResult } from "@testing-library/react";
import type { ReactElement } from "react";
import { ThemeProvider } from "../theme/ThemeProvider";
import type { ThemeMode } from "../theme/types";

/** Render a component tree wrapped in a ThemeProvider for tests. */
export function renderWithTheme(
  ui: ReactElement,
  options: { mode?: ThemeMode } & Omit<RenderOptions, "wrapper"> = {},
): RenderResult {
  const { mode = "light", ...rest } = options;
  return render(ui, {
    wrapper: ({ children }) => <ThemeProvider defaultMode={mode}>{children}</ThemeProvider>,
    ...rest,
  });
}
