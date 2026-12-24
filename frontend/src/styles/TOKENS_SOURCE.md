# Token provenance

The color, shadow, radius and typography tokens of this design system are taken
verbatim from the standalone UX prototype, not recalculated (decision D1).

- Source file: `docs/a2a-studio.html` in the repository root
  `/home/dimtech/Desktop/Geoffrey/a2a-app`.
- Pinned digest: SHA-256 `0708298f93676449434d3dfc5b2261fd527bd818ee00fb35292a3df5b781911e`.
- The `:root` (Light) block is line 4 of the prototype; the `[data-theme=dark]`
  (Dark) block is line 5.

`scripts/check-tokens.mjs` reconstructs the source from the path above when it is
present (override with the `PROTOTYPE_HTML` environment variable), verifies the
digest, then compares the extracted variable names and values against
`light.css`, `dark.css` and `tokens.css`. When the source is absent it compares
against the reference blocks frozen below and reports the expected digest.

The spacing and layout scales (8/12/16/24 spacing, 7-12px radius, sidebar 222px,
top bar 55px, content 1600px, inspector 322-360px) come from the "Principes de
design et implémentation" section of `docs/README.md`; they are design
invariants, not CSS custom properties of the prototype.

## Reference block — Light (`:root`)

```css
:root{color-scheme:light;--text:#202126;--secondary:#484b53;--muted:#777a84;--edge:#e5e6e9;--panel:#fff;--base:#fbfbfc;--sidebar:#f2f3f5;--hover:#f1f3f6;--sel:#e5e8ec;--selected:#eff4fc;--accent:#346bc1;--accent-bg:#edf3ff;--green:#28794f;--green-bg:#edf6f1;--amber:#936618;--amber-bg:#fff5e3;--red:#b64b48;--red-bg:#fceeed;--violet:#7562a7;--violet-bg:#f1eefb;--primary:#25262b;--on:#fff;--shadow:0 16px 55px #22233319;--radius:12px;font:13px -apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI",sans-serif;letter-spacing:-.08px;font-synthesis:none;-webkit-font-smoothing:antialiased}
```

## Reference block — Dark (`[data-theme=dark]`)

```css
[data-theme=dark]{color-scheme:dark;--text:#ededf0;--secondary:#c1c2ca;--muted:#9698a3;--edge:#36383f;--panel:#25262c;--base:#202126;--sidebar:#1c1d22;--hover:#32343c;--sel:#383a44;--selected:#303a50;--accent:#93b5f1;--accent-bg:#2e3c56;--green:#8bcfa8;--green-bg:#2b3d34;--amber:#e3ba73;--amber-bg:#42392b;--red:#f0a3a0;--red-bg:#472e31;--violet:#b8a8eb;--violet-bg:#3a334d;--primary:#e8e9ee;--on:#23242a;--shadow:0 16px 55px #0005}
```
