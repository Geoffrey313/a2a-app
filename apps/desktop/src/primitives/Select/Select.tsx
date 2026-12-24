import { forwardRef, useId, type SelectHTMLAttributes } from "react";
import { ChevronDown } from "lucide-react";
import { Spinner } from "../_internal/Spinner";
import { cx } from "../_internal/cx";
import styles from "./Select.module.css";

export interface SelectOption {
  value: string;
  label: string;
}

export interface SelectProps
  extends Omit<SelectHTMLAttributes<HTMLSelectElement>, "children"> {
  label?: string;
  options: SelectOption[];
  /** Blocks selection and shows a busy indicator while options load. */
  loading?: boolean;
}

/** Native select with a bound label. Exposes disabled, focus and loading. */
export const Select = forwardRef<HTMLSelectElement, SelectProps>(function Select(
  { label, options, loading = false, disabled, id, className, ...rest },
  ref,
) {
  const autoId = useId();
  const selectId = id ?? autoId;
  const isDisabled = disabled === true || loading;
  return (
    <div className={cx(styles.field, className)}>
      {label && (
        <label className={styles.label} htmlFor={selectId}>
          {label}
        </label>
      )}
      <div className={styles.control}>
        <select
          ref={ref}
          id={selectId}
          className={styles.select}
          disabled={isDisabled}
          aria-busy={loading || undefined}
          {...rest}
        >
          {options.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
        <span className={styles.adornment} aria-hidden="true">
          {loading ? <Spinner size={13} /> : <ChevronDown size={14} focusable="false" />}
        </span>
      </div>
    </div>
  );
});
