import { useEffect } from 'react';
import { useTheme } from '../theme';
import { getPreferences } from '../api/settings';

/**
 * Applies the stored appearance preference once at startup.
 *
 * Mounted inside the ThemeProvider, it reads the preference and applies it
 * through the provider's own mode setter, which rehydrates the theme already on
 * screen. It does not change the provider's defaultMode prop, which is only a
 * one-time initializer and would not re-apply. If the daemon cannot be reached,
 * the theme stays on its system default, so a missing daemon never blocks the
 * appearance.
 */
export function AppearanceSync() {
  const { setMode } = useTheme();
  useEffect(() => {
    let live = true;
    getPreferences()
      .then((prefs) => {
        if (live) {
          setMode(prefs.appearance);
        }
      })
      .catch(() => {
        // Best effort: without the daemon the theme stays on the system default.
      });
    return () => {
      live = false;
    };
  }, [setMode]);
  return null;
}
