import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach, expect } from "vitest";
import { toHaveNoViolations } from "jest-axe";

expect.extend(toHaveNoViolations);

// This project's vitest config does not enable globals, so Testing Library's
// automatic cleanup is not registered. Unmount rendered trees after each test
// so queries never see elements left by a previous test.
afterEach(() => {
  cleanup();
});

// jsdom has no matchMedia. Provide a controllable stub so that System-mode
// theme behavior can be exercised deterministically via setPrefersDark().
type Listener = (event: MediaQueryListEvent) => void;

let prefersDark = false;
const listeners = new Set<Listener>();

export function setPrefersDark(value: boolean): void {
  prefersDark = value;
  const event = { matches: value, media: "(prefers-color-scheme: dark)" } as MediaQueryListEvent;
  for (const listener of listeners) {
    listener(event);
  }
}

window.matchMedia = (query: string): MediaQueryList => {
  const isDarkQuery = query.includes("prefers-color-scheme: dark");
  return {
    get matches() {
      return isDarkQuery ? prefersDark : false;
    },
    media: query,
    onchange: null,
    addEventListener: (_type: string, listener: Listener) => listeners.add(listener),
    removeEventListener: (_type: string, listener: Listener) => listeners.delete(listener),
    addListener: (listener: Listener) => listeners.add(listener),
    removeListener: (listener: Listener) => listeners.delete(listener),
    dispatchEvent: () => true,
  } as unknown as MediaQueryList;
};

afterEach(() => {
  prefersDark = false;
  listeners.clear();
  delete document.documentElement.dataset.theme;
});
