import {
  useCallback,
  useEffect,
  useId,
  useRef,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import { Button, type ButtonVariant } from "../Button/Button";
import styles from "./Dialog.module.css";

/** Typed primary action. Its control is disabled while the dialog is loading,
 *  so a pending confirmation cannot run by click or keyboard. */
export interface DialogConfirm {
  label: string;
  onConfirm: () => void;
  variant?: ButtonVariant;
}

export interface DialogProps {
  open: boolean;
  onClose: () => void;
  title: string;
  children: ReactNode;
  /** Custom footer. Ignored when `confirm` is set. */
  footer?: ReactNode;
  /** Primary action rendered in the footer with a secondary close button. */
  confirm?: DialogConfirm;
  /** Label of the secondary close button rendered with `confirm`. */
  cancelLabel?: string;
  /** Marks the dialog busy while loading and disables the confirm action. */
  loading?: boolean;
  /** Element focused when the dialog opens; defaults to the dialog itself. */
  initialFocusRef?: RefObject<HTMLElement | null>;
}

const FOCUSABLE =
  'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

/**
 * Modal dialog. Traps focus while open, moves initial focus inside, closes on
 * Escape or overlay click, and restores focus to the trigger on close.
 */
export function Dialog({
  open,
  onClose,
  title,
  children,
  footer,
  confirm,
  cancelLabel = "Cancel",
  loading = false,
  initialFocusRef,
}: DialogProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const previousFocus = useRef<HTMLElement | null>(null);
  const titleId = useId();

  useEffect(() => {
    if (!open) {
      return;
    }
    previousFocus.current = document.activeElement as HTMLElement | null;
    const target = initialFocusRef?.current ?? panelRef.current;
    target?.focus();
    return () => {
      previousFocus.current?.focus();
    };
  }, [open, initialFocusRef]);

  const onKeyDown = useCallback(
    (event: KeyboardEvent<HTMLDivElement>) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key !== "Tab" || !panelRef.current) {
        return;
      }
      const items = Array.from(panelRef.current.querySelectorAll<HTMLElement>(FOCUSABLE));
      if (items.length === 0) {
        event.preventDefault();
        panelRef.current.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      if (event.shiftKey && (active === first || active === panelRef.current)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && active === last) {
        event.preventDefault();
        first.focus();
      }
    },
    [onClose],
  );

  if (!open) {
    return null;
  }

  // A typed confirm renders its own action row; the confirm control is disabled
  // while loading so the pending action cannot run, while Cancel and Escape
  // still close the dialog.
  const actions = confirm ? (
    <>
      <Button variant="ghost" onClick={onClose}>
        {cancelLabel}
      </Button>
      <Button variant={confirm.variant ?? "primary"} loading={loading} onClick={confirm.onConfirm}>
        {confirm.label}
      </Button>
    </>
  ) : (
    footer
  );

  return createPortal(
    // eslint-disable-next-line jsx-a11y/no-static-element-interactions
    <div className={styles.overlay} onMouseDown={onClose}>
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
      <div
        ref={panelRef}
        className={styles.panel}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-busy={loading || undefined}
        tabIndex={-1}
        onKeyDown={onKeyDown}
        onMouseDown={(event) => event.stopPropagation()}
        data-expect-token="panel"
      >
        <h2 id={titleId} className={styles.title}>
          {title}
        </h2>
        <div className={styles.body} data-expect-text-token="secondary">
          {children}
        </div>
        {actions && <div className={styles.footer}>{actions}</div>}
      </div>
    </div>,
    document.body,
  );
}
