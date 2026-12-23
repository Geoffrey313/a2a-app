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

// The dot renders the tone foreground token (tones.css). Exposed to the CA-02
// recipe so a status drawn in the wrong semantic colour (e.g. a red Verified) is
// rejected. A neutral tone resolves to --secondary.
const TONE_SURFACE_TOKEN: Record<BadgeTone, string> = {
  accent: "accent",
  violet: "violet",
  green: "green",
  amber: "amber",
  red: "red",
  neutral: "secondary",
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
      <span
        className={cx(styles.dot, loading && styles.pulse)}
        aria-hidden="true"
        data-expect-token={disabled ? undefined : TONE_SURFACE_TOKEN[STATUS_TONE[status]]}
      />
      <span className={styles.label}>{label}</span>
    </span>
  );
}
