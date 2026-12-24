import { X } from "lucide-react";
import type { ReactNode } from "react";
import { cx } from "../_internal/cx";
import "../_internal/tones.css";
import styles from "./Badge.module.css";

export type BadgeTone = "neutral" | "accent" | "green" | "amber" | "red" | "violet";

export interface BadgeProps {
  children: ReactNode;
  tone?: BadgeTone;
  /** Dimmed, non-actionable variant. */
  disabled?: boolean;
  /** Placeholder variant shown while the underlying value is loading. */
  loading?: boolean;
  /** When set, the badge becomes interactive and renders a focusable remove control. */
  onRemove?: () => void;
  removeLabel?: string;
}

/**
 * Compact status label. Passive by default (no tab stop). Supplying onRemove
 * makes it interactive: only then is a focusable, labelled control rendered.
 */
export function Badge({
  children,
  tone = "neutral",
  disabled = false,
  loading = false,
  onRemove,
  removeLabel = "Remove",
}: BadgeProps) {
  if (loading) {
    return <span className={cx(styles.badge, styles.loading)} data-tone={tone} aria-busy="true" />;
  }
  return (
    <span
      className={cx(styles.badge, disabled && styles.disabled)}
      data-tone={tone}
      data-disabled={disabled || undefined}
    >
      <span className={styles.text}>{children}</span>
      {onRemove && !disabled && (
        <button type="button" className={styles.remove} aria-label={removeLabel} onClick={onRemove}>
          <X size={12} aria-hidden="true" focusable="false" />
        </button>
      )}
    </span>
  );
}
