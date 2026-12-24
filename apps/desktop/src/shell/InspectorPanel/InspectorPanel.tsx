import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { X } from "lucide-react";
import { Button } from "../../primitives/Button/Button";
import styles from "./InspectorPanel.module.css";

export interface InspectorPanelProps {
  title: ReactNode;
  children: ReactNode;
  onClose?: () => void;
  minWidth?: number;
  maxWidth?: number;
  defaultWidth?: number;
}

const STEP = 8;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/**
 * Right-hand inspector, resizable within [minWidth, maxWidth]. The resizer is a
 * focusable separator: Arrow Left/Right adjust the width and report aria-valuenow.
 */
export function InspectorPanel({
  title,
  children,
  onClose,
  minWidth = 322,
  maxWidth = 360,
  defaultWidth = 322,
}: InspectorPanelProps) {
  const [width, setWidth] = useState(() => clamp(defaultWidth, minWidth, maxWidth));
  const dragging = useRef(false);

  const applyDelta = useCallback(
    (delta: number) => setWidth((current) => clamp(current + delta, minWidth, maxWidth)),
    [minWidth, maxWidth],
  );

  useEffect(() => {
    const onMove = (event: PointerEvent) => {
      if (dragging.current) {
        applyDelta(-event.movementX);
      }
    };
    const onUp = () => {
      dragging.current = false;
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  }, [applyDelta]);

  const onSeparatorKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      applyDelta(STEP);
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      applyDelta(-STEP);
    }
  };

  return (
    <aside className={styles.panel} style={{ width }} aria-label="Inspector" data-expect-token="panel">
      {/* eslint-disable jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-noninteractive-tabindex */}
      <div
        className={styles.resizer}
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize inspector"
        aria-valuemin={minWidth}
        aria-valuemax={maxWidth}
        aria-valuenow={width}
        tabIndex={0}
        onPointerDown={() => {
          dragging.current = true;
        }}
        onKeyDown={onSeparatorKeyDown}
      />
      {/* eslint-enable jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-noninteractive-tabindex */}
      <div className={styles.inner}>
        <div className={styles.head}>
          <h2 className={styles.title}>{title}</h2>
          {onClose && <Button variant="ghost" aria-label="Close inspector" startIcon={<X size={14} />} onClick={onClose} />}
        </div>
        <div className={styles.body}>{children}</div>
      </div>
    </aside>
  );
}
