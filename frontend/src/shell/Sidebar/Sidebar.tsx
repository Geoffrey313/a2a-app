import { useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { cx } from "../../primitives/_internal/cx";
import styles from "./Sidebar.module.css";

export interface SidebarItem {
  id: string;
  label: string;
  icon?: ReactNode;
  count?: number;
}

export interface SidebarGroup {
  id: string;
  label?: string;
  items: SidebarItem[];
}

export interface SidebarProps {
  groups: SidebarGroup[];
  activeId?: string;
  onSelect?: (id: string) => void;
  header?: ReactNode;
  footer?: ReactNode;
  ariaLabel?: string;
}

/**
 * Desktop navigation rail. Implements the roving tabindex pattern: one tab stop
 * for the whole rail, Arrow Up/Down move focus between items, Home/End jump.
 */
export function Sidebar({
  groups,
  activeId,
  onSelect,
  header,
  footer,
  ariaLabel = "Primary",
}: SidebarProps) {
  const flat = useMemo(() => groups.flatMap((group) => group.items), [groups]);
  const activeIndex = Math.max(
    0,
    flat.findIndex((item) => item.id === activeId),
  );
  const [focusIndex, setFocusIndex] = useState(activeIndex);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const focusAt = (index: number) => {
    const clamped = (index + flat.length) % flat.length;
    setFocusIndex(clamped);
    itemRefs.current[clamped]?.focus();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault();
        focusAt(index + 1);
        break;
      case "ArrowUp":
        event.preventDefault();
        focusAt(index - 1);
        break;
      case "Home":
        event.preventDefault();
        focusAt(0);
        break;
      case "End":
        event.preventDefault();
        focusAt(flat.length - 1);
        break;
      default:
        break;
    }
  };

  let index = -1;
  return (
    <nav className={styles.sidebar} aria-label={ariaLabel} data-expect-token="sidebar">
      {header && <div className={styles.header}>{header}</div>}
      <div className={styles.scroll}>
        {groups.map((group) => (
          <div key={group.id} className={styles.group}>
            {group.label && <div className={styles.groupLabel}>{group.label}</div>}
            {group.items.map((item) => {
              index += 1;
              const itemIndex = index;
              const isActive = item.id === activeId;
              return (
                <button
                  key={item.id}
                  type="button"
                  ref={(node) => {
                    itemRefs.current[itemIndex] = node;
                  }}
                  className={cx(styles.item, isActive && styles.active)}
                  tabIndex={itemIndex === focusIndex ? 0 : -1}
                  aria-current={isActive ? "page" : undefined}
                  onClick={() => onSelect?.(item.id)}
                  onKeyDown={(event) => onKeyDown(event, itemIndex)}
                >
                  {item.icon && (
                    <span className={styles.icon} aria-hidden="true">
                      {item.icon}
                    </span>
                  )}
                  <span className={styles.label}>{item.label}</span>
                  {item.count !== undefined && <span className={styles.count}>{item.count}</span>}
                </button>
              );
            })}
          </div>
        ))}
      </div>
      {footer && <div className={styles.footer}>{footer}</div>}
    </nav>
  );
}
