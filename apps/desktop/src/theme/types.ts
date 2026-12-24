export type ThemeMode = "light" | "dark" | "system";
export type ResolvedTheme = "light" | "dark";

export interface ThemeContextValue {
  /** The mode chosen by the user: an explicit theme or "system". */
  mode: ThemeMode;
  /** The theme actually applied, with "system" resolved against the OS. */
  resolvedTheme: ResolvedTheme;
  setMode: (mode: ThemeMode) => void;
}
