import { forwardRef, useId, type InputHTMLAttributes } from "react";
import { Spinner } from "../_internal/Spinner";
import { cx } from "../_internal/cx";
import styles from "./Input.module.css";

export interface InputProps extends InputHTMLAttributes<HTMLInputElement> {
  label?: string;
  /** Shows a busy indicator and blocks typing while a value is being fetched. */
  loading?: boolean;
  invalid?: boolean;
}

/** Text field. Exposes disabled, focus and loading states with a bound label. */
export const Input = forwardRef<HTMLInputElement, InputProps>(function Input(
  { label, loading = false, invalid = false, disabled, id, className, ...rest },
  ref,
) {
  const autoId = useId();
  const inputId = id ?? autoId;
  const isDisabled = disabled === true || loading;
  return (
    <div className={cx(styles.field, className)}>
      {label && (
        <label className={styles.label} htmlFor={inputId}>
          {label}
        </label>
      )}
      <div className={styles.control}>
        <input
          ref={ref}
          id={inputId}
          className={styles.input}
          disabled={isDisabled}
          aria-invalid={invalid || undefined}
          aria-busy={loading || undefined}
          data-invalid={invalid || undefined}
          {...rest}
        />
        {loading && (
          <span className={styles.adornment}>
            <Spinner size={13} />
          </span>
        )}
      </div>
    </div>
  );
});
