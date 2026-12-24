# A2A Studio

Desktop orchestration console for agentic development workflows, built as a
compiled desktop application for macOS and Linux. This repository is the
application bootstrap: a compilable monorepo with pinned toolchains and a
verifiable CI pipeline. It contains no business functionality yet.

## Repository layout

| Path | Role |
|------|------|
| `crates/a2a-core` | Shared Rust library: application metadata. |
| `crates/a2a-daemon` | `a2ad` binary: local daemon skeleton with a health endpoint. |
| `crates/a2a-cli` | `a2a` binary: command line interface skeleton. |
| `apps/desktop` | React + Vite + TypeScript frontend. |
| `apps/desktop/src-tauri` | Tauri 2 desktop shell (`a2a-desktop` binary). |

## Prerequisites

- Rust toolchain pinned by `rust-toolchain.toml` (1.100.1, installed via
  [rustup](https://rustup.rs)).
- Node.js 22.23.2 (see `apps/desktop/.nvmrc`).
- pnpm 9.15.0, enabled through corepack: `corepack enable`.
- Linux only, for the Tauri build: WebKitGTK and GTK development packages.

  ```sh
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev \
    librsvg2-dev libayatana-appindicator3-dev patchelf
  ```

  macOS uses the system WebKit and needs no extra package.

## Backend: build and test (Rust)

These commands cover the headless crates (`a2a-core`, `a2a-daemon`,
`a2a-cli`) and exclude the Tauri desktop crate, so they run without the
WebKitGTK prerequisites. They are identical on macOS and Linux. Run from the
repository root:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --exclude a2a-desktop --all-targets -- -D warnings
cargo test --locked --workspace --exclude a2a-desktop
cargo build --locked --workspace --exclude a2a-desktop --release
cargo run --locked -p a2a-cli -- --version
```

The daemon listens on a loopback interface only. `A2AD_ADDR` may change the
port, but a non-loopback address is rejected at startup:

```sh
A2AD_ADDR=127.0.0.1:8787 cargo run --locked -p a2a-daemon
curl http://127.0.0.1:8787/health
```

## Frontend: web development mode

The frontend is developed and previewed in a browser before the desktop
application is compiled. Start the Vite dev server on loopback:

```sh
cd apps/desktop
pnpm install --frozen-lockfile
pnpm run lint
pnpm run typecheck
pnpm run test
pnpm run dev
```

The server listens on `127.0.0.1:5173` with a strict port. To view it from a
machine with a display, forward the port over SSH and open the local URL:

```sh
ssh -N -L 5173:127.0.0.1:5173 <remote-host>
# then open http://localhost:5173 and confirm the "A2A Studio" window
```

## Desktop build (unsigned)

The desktop binary is compiled without bundling or signing:

```sh
cd apps/desktop
pnpm tauri build --no-bundle -- --locked
# binary at target/release/a2a-desktop (workspace target directory)
```

The command is the same on macOS and Linux; install the per-OS prerequisites
above first (Linux needs the WebKitGTK packages, macOS uses the system WebKit).
On macOS the unsigned build runs locally; the macOS CI leg, signed packaging
(DMG, AppImage, .deb), notarization and the native window launch recipe are
delivered in a later milestone.

## Continuous integration

`.github/workflows/ci.yml` runs on push and pull request on `ubuntu-latest`.
It installs the pinned toolchains, runs the Rust and frontend lint, type, test
and build gates, compiles the unsigned desktop binary, and uploads the binary
as an artifact. A lint or test failure fails the pipeline.

Native macOS validation (build, window launch and signed distribution) is
delivered in a later milestone; adding a macOS leg to the matrix is a one-line
change to the `os` list when a macOS runner is available.
