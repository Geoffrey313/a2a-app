import { Monitor, Moon, Search, Sun } from "lucide-react";
import type { ReactNode } from "react";
import { Button } from "../../primitives/Button/Button";
import { useTheme } from "../../theme/useTheme";
import type { ThemeMode } from "../../theme/types";
import styles from "./TopBar.module.css";

export interface TopBarProps {
  title: ReactNode;
  actions?: ReactNode;
  /** Opens the command palette; also wired to the keyboard shortcut elsewhere. */
  onOpenCommand?: () => void;
}

const NEXT_MODE: Record<ThemeMode, ThemeMode> = {
  light: "dark",
  dark: "system",
  system: "light",
};

const MODE_LABEL: Record<ThemeMode, string> = {
  light: "Theme: light",
  dark: "Theme: dark",
  system: "Theme: system",
};

/** Top application bar: title, actions, command palette trigger and theme toggle. */
export function TopBar({ title, actions, onOpenCommand }: TopBarProps) {
  const { mode, setMode } = useTheme();
  const ModeIcon = mode === "light" ? Sun : mode === "dark" ? Moon : Monitor;

  return (
    <header className={styles.topbar} data-expect-token="panel">
      <div className={styles.title}>{title}</div>
      <div className={styles.actions}>
        {actions}
        {onOpenCommand && (
          <Button variant="ghost" startIcon={<Search size={14} />} onClick={onOpenCommand}>
            Search
            <kbd className={styles.kbd}>⌘K</kbd>
          </Button>
        )}
        <Button
          variant="ghost"
          aria-label={MODE_LABEL[mode]}
          startIcon={<ModeIcon size={14} />}
          onClick={() => setMode(NEXT_MODE[mode])}
        />
      </div>
    </header>
  );
}
