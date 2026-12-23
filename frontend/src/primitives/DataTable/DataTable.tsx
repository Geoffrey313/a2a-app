import { type KeyboardEvent, type ReactNode } from "react";
import { cx } from "../_internal/cx";
import styles from "./DataTable.module.css";

export interface DataTableColumn<T> {
  key: string;
  header: ReactNode;
  render?: (row: T) => ReactNode;
}

export interface DataTableProps<T> {
  columns: Array<DataTableColumn<T>>;
  rows: T[];
  getRowId: (row: T) => string;
  /** Accessible table name, rendered as the caption. */
  caption: string;
  loading?: boolean;
  /** Read-only, non-interactive variant. */
  disabled?: boolean;
  emptyText?: string;
  /** When set, rows become keyboard-focusable and activable. */
  onRowActivate?: (row: T) => void;
}

function cellValue<T>(row: T, column: DataTableColumn<T>): ReactNode {
  if (column.render) {
    return column.render(row);
  }
  return String((row as Record<string, unknown>)[column.key] ?? "");
}

/** Typed data table. Exposes loading (skeleton), disabled and focusable rows. */
export function DataTable<T>({
  columns,
  rows,
  getRowId,
  caption,
  loading = false,
  disabled = false,
  emptyText = "No rows",
  onRowActivate,
}: DataTableProps<T>) {
  const interactive = onRowActivate !== undefined && !disabled && !loading;

  const onKeyDown = (event: KeyboardEvent<HTMLTableRowElement>, row: T) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      onRowActivate?.(row);
    }
  };

  return (
    <div className={styles.wrap}>
      <table
        className={cx(styles.table, disabled && styles.disabled)}
        aria-busy={loading || undefined}
        aria-disabled={disabled || undefined}
      >
        <caption className={styles.caption}>{caption}</caption>
        <thead>
          <tr>
            {columns.map((column) => (
              <th key={column.key} scope="col" className={styles.th}>
                {column.header}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {loading &&
            Array.from({ length: 3 }).map((_, index) => (
              <tr key={`skeleton-${index}`} aria-hidden="true">
                {columns.map((column) => (
                  <td key={column.key} className={styles.td}>
                    <span className={styles.skeleton} />
                  </td>
                ))}
              </tr>
            ))}
          {!loading && rows.length === 0 && (
            <tr>
              <td className={styles.empty} colSpan={columns.length}>
                {emptyText}
              </td>
            </tr>
          )}
          {!loading &&
            rows.map((row) => (
              <tr
                key={getRowId(row)}
                className={cx(interactive && styles.rowInteractive)}
                tabIndex={interactive ? 0 : undefined}
                onClick={interactive ? () => onRowActivate?.(row) : undefined}
                onKeyDown={interactive ? (event) => onKeyDown(event, row) : undefined}
              >
                {columns.map((column) => (
                  <td key={column.key} className={styles.td}>
                    {cellValue(row, column)}
                  </td>
                ))}
              </tr>
            ))}
        </tbody>
      </table>
    </div>
  );
}
