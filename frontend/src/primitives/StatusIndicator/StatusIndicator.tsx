import { cx } from "../_internal/cx";
import "../_internal/tones.css";
import styles from "./StatusIndicator.module.css";
import type { BadgeTone } from "../Badge/Badge";

export type Status =
  | "active"
  | "review"
  | "verified"
  | "waiting"
  | "error"
  | "idle"
  | "offline";

const STATUS_TONE: Record<Status, BadgeTone> = {
  active: "accent",
  review: "violet",
  verified: "green",
  waiting: "amber",
  error: "red",
  idle: "neutral",
  offline: "neutral",
};

export interface StatusIndicatorProps {
  status: Status;
  /** Visible status text, always rendered alongside the color (never color alone). */
  label: string;
  loading?: boolean;
  disabled?: boolean;
}

/**
 * Status dot with a mandatory text label. Passive: it carries role="status" and
 * no tab stop. The color is a semantic token; the text is always shown.
 */
export function StatusIndicator({ status, label, loading = false, disabled = false }: StatusIndicatorProps) {
  return (
    <span
      className={cx(styles.indicator, disabled && styles.disabled)}
      data-tone={STATUS_TONE[status]}
      data-disabled={disabled || undefined}
      role="status"
      aria-busy={loading || undefined}
    >
      <span className={cx(styles.dot, loading && styles.pulse)} aria-hidden="true" />
      <span className={styles.label}>{label}</span>
    </span>
  );
}
