import { type KeyboardEvent, type ReactNode } from "react";
import { cx } from "../_internal/cx";
import styles from "./Card.module.css";

export interface CardProps {
  children: ReactNode;
  header?: ReactNode;
  /** Makes the whole card a single activable control with keyboard support. */
  interactive?: boolean;
  onActivate?: () => void;
  disabled?: boolean;
  loading?: boolean;
  "aria-label"?: string;
}

/**
 * Surface container. Passive by default (no tab stop); its interactive children
 * keep their own focus. When interactive, the card itself becomes an activable,
 * keyboard-focusable control.
 */
export function Card({
  children,
  header,
  interactive = false,
  onActivate,
  disabled = false,
  loading = false,
  ...rest
}: CardProps) {
  const body = loading ? <CardSkeleton /> : children;

  if (interactive) {
    const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
      if (disabled || loading) {
        return;
      }
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        onActivate?.();
      }
    };
    return (
      <div
        className={cx(styles.card, styles.interactive, disabled && styles.disabled)}
        role="button"
        tabIndex={disabled ? -1 : 0}
        aria-disabled={disabled || undefined}
        aria-busy={loading || undefined}
        onClick={disabled || loading ? undefined : onActivate}
        onKeyDown={onKeyDown}
        data-expect-token="panel"
        {...rest}
      >
        {header && <div className={styles.header}>{header}</div>}
        {body}
      </div>
    );
  }

  return (
    <section
      className={cx(styles.card, disabled && styles.disabled)}
      data-disabled={disabled || undefined}
      aria-busy={loading || undefined}
      data-expect-token="panel"
      {...rest}
    >
      {header && <div className={styles.header}>{header}</div>}
      {body}
    </section>
  );
}

function CardSkeleton() {
  return (
    <div className={styles.skeleton} aria-hidden="true">
      <span className={styles.line} />
      <span className={styles.line} />
    </div>
  );
}
