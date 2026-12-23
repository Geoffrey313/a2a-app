import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { Dialog } from "../../primitives/Dialog/Dialog";
import styles from "./CommandPalette.module.css";

export interface Command {
  id: string;
  label: string;
  hint?: string;
  run: () => void;
}

export interface CommandPaletteProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  commands: Command[];
  placeholder?: string;
}

/**
 * Command palette opened with Cmd/Ctrl+K. Reuses Dialog for the modal behavior
 * (focus trap, Escape, focus restoration) and adds a filterable command list
 * navigated with Arrow Up/Down and run with Enter.
 */
export function CommandPalette({
  open,
  onOpenChange,
  commands,
  placeholder = "Type a command",
}: CommandPaletteProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const listId = useId();
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);

  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        onOpenChange(!open);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onOpenChange]);

  useEffect(() => {
    if (open) {
      setQuery("");
      setActiveIndex(0);
    }
  }, [open]);

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (needle === "") {
      return commands;
    }
    return commands.filter((command) => command.label.toLowerCase().includes(needle));
  }, [commands, query]);

  const runAt = (index: number) => {
    const command = filtered[index];
    if (command) {
      command.run();
      onOpenChange(false);
    }
  };

  const onInputKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveIndex((current) => Math.min(current + 1, filtered.length - 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveIndex((current) => Math.max(current - 1, 0));
    } else if (event.key === "Enter") {
      event.preventDefault();
      runAt(activeIndex);
    }
  };

  const hasResults = filtered.length > 0;
  const activeOptionId = filtered[activeIndex] ? `${listId}-${filtered[activeIndex].id}` : undefined;

  return (
    <Dialog open={open} onClose={() => onOpenChange(false)} title="Commands" initialFocusRef={inputRef}>
      <div className={styles.palette}>
        <input
          ref={inputRef}
          className={styles.input}
          type="text"
          role="combobox"
          aria-expanded={hasResults}
          aria-controls={hasResults ? listId : undefined}
          aria-activedescendant={activeOptionId}
          aria-label="Command"
          placeholder={placeholder}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setActiveIndex(0);
          }}
          onKeyDown={onInputKeyDown}
        />
        {hasResults ? (
          <ul className={styles.list} id={listId} role="listbox" aria-label="Commands">
            {filtered.map((command, index) => (
              <li
                key={command.id}
                id={`${listId}-${command.id}`}
                role="option"
                aria-selected={index === activeIndex}
                className={index === activeIndex ? styles.optionActive : styles.option}
                onMouseEnter={() => setActiveIndex(index)}
                onMouseDown={(event) => {
                  event.preventDefault();
                  runAt(index);
                }}
              >
                <span>{command.label}</span>
                {command.hint && <span className={styles.hint}>{command.hint}</span>}
              </li>
            ))}
          </ul>
        ) : (
          <p className={styles.empty} role="status">
            No matching command
          </p>
        )}
      </div>
    </Dialog>
  );
}
