import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from "react";
import { Spinner } from "../_internal/Spinner";
import { cx } from "../_internal/cx";
import styles from "./Button.module.css";

export type ButtonVariant = "primary" | "default" | "ghost" | "danger";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  /** Shows a spinner, marks the control busy and blocks interaction. */
  loading?: boolean;
  /** Leading icon; replaced by the spinner while loading. */
  startIcon?: ReactNode;
}

/**
 * Themed button. Exposes disabled, focus (shared :focus-visible ring) and
 * loading states. Icon-only buttons must receive an aria-label from the caller.
 */
export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "default", loading = false, disabled, startIcon, children, type = "button", className, ...rest },
  ref,
) {
  const isDisabled = disabled === true || loading;
  // The primary variant is a CA-02 representative surface: its background is the
  // --primary token and its text the --on token. The recipe asserts both.
  const isPrimary = variant === "primary";
  return (
    <button
      ref={ref}
      type={type}
      className={cx(styles.btn, styles[variant], className)}
      disabled={isDisabled}
      aria-busy={loading || undefined}
      data-loading={loading || undefined}
      data-expect-token={isPrimary ? "primary" : undefined}
      data-expect-text-token={isPrimary ? "on" : undefined}
      {...rest}
    >
      {loading ? <Spinner /> : startIcon}
      {children !== undefined && children !== null && <span className={styles.label}>{children}</span>}
    </button>
  );
});
