# A2A Studio design system

Shared frontend design system for the A2A Studio desktop application: CSS tokens,
Light/Dark/System themes, typed UI primitives and the desktop shell. It is a
standalone, framework-neutral React package (no Tauri runtime coupling) that
mounts into the application shell delivered by the build foundation.

## Install and scripts

Requires Node 22 and pnpm 9.

```bash
pnpm install --frozen-lockfile
pnpm typecheck        # tsc --noEmit, strict
pnpm lint             # eslint
pnpm lint:styles      # stylelint (no hex outside theme files) + token provenance
pnpm test             # vitest unit, contract and a11y (jsdom)
pnpm build-storybook  # static catalog
pnpm verify:browser   # build + real-browser recipe (axe + rendered-style + focus)
```

`pnpm storybook` runs the catalog locally on port 6006.

## Structure

- `src/styles` — global styles split by concern: `tokens.css` (theme-agnostic
  scales), `typography.css`, `light.css` and `dark.css` (the only files with
  hexadecimal colors), `global.css`, assembled by `index.css`.
- `src/theme` — `ThemeProvider` and `useTheme` (Light/Dark/System, System tracks
  the OS preference live, selection held in memory).
- `src/primitives` — Button, Badge, Card, Input, Select, Dialog, DataTable,
  StatusIndicator.
- `src/shell` — AppShell, Sidebar, TopBar, InspectorPanel, CommandPalette.

Consumers import from the package entry (`src/index.ts`) and import the global
styles once (`@a2a/design-system/styles`).

## Token provenance

Color, shadow, radius and typography tokens are taken verbatim from the UX
prototype (`docs/a2a-studio.html`), not recalculated. `scripts/check-tokens.mjs`
verifies the pinned prototype digest and compares the extracted variables against
the theme files. See `src/styles/TOKENS_SOURCE.md`.

## Browser verification recipe

`pnpm verify:browser` builds the catalog, serves it and runs the Storybook
test-runner twice, emulating a light then a dark OS preference. For every story
it asserts, in a real Chromium:

1. the applied `data-theme` and the rendered surface and text colors match the
   active theme tokens (catches a surface that does not switch with the theme);
2. axe reports no violations, including `color-contrast` and `button-name`;
3. on shell focus stories, the keyboard focus indicator is actually rendered.

Manual cross-check: run `pnpm storybook`, use the Theme toolbar and your OS
appearance setting, and confirm focus rings and contrast in both themes.

## Build foundation dependency

Final acceptance is conditioned on an identifiable build foundation (A2A-US-001)
into which this package's public entry mounts. That integration is a human
Merge Request step; it performs no automatic merge.
