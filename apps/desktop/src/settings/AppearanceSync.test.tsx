import { render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { ThemeProvider } from '../theme';
import { AppearanceSync } from './AppearanceSync';

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  document.documentElement.dataset.theme = '';
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('applies the stored dark appearance at startup without opening Settings', async () => {
  h.invoke.mockImplementation((cmd: string) => {
    if (cmd === 'get_preferences') {
      return Promise.resolve({
        appearance: 'dark',
        default_review_mode: 'single',
        default_decomposition: 'us',
        notifications: { stopped_flow: true, review_requested: true },
      });
    }
    return Promise.reject(new Error(`no handler for ${cmd}`));
  });

  // The system default is light; only the stored preference turns it dark.
  render(
    <ThemeProvider defaultMode="system">
      <AppearanceSync />
    </ThemeProvider>,
  );

  await waitFor(() => {
    expect(document.documentElement.dataset.theme).toBe('dark');
  });
});

it('leaves the theme on its default when the daemon is unreachable', async () => {
  h.invoke.mockRejectedValue(new Error('unreachable'));
  render(
    <ThemeProvider defaultMode="light">
      <AppearanceSync />
    </ThemeProvider>,
  );
  // No throw, and the light default is kept.
  await waitFor(() => {
    expect(document.documentElement.dataset.theme).toBe('light');
  });
});
