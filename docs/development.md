# Development — screenshow

Developer documentation for the screenshow repository. If you just want to
*run* the slideshow, see the [root README](../README.md).

## Repository layout

```
screenshow/
├── apps/active/
│   ├── screenshow/        # the slideshow app — Rust crate (the main artifact)
│   └── web/               # Next.js web app (early skeleton)
├── packages/active/
│   └── ui/                # shared UI package (skeleton)
├── docs/                  # documentation
├── justfile               # command runner recipes (just build, just test, …)
├── devbox.json            # reproducible dev environment
├── nx.json                # Nx workspace configuration
└── pnpm-workspace.yaml    # pnpm workspace + dependency catalog
```

## The slideshow app (Rust)

The app is a plain Cargo project; everything important happens in
`apps/active/screenshow`:

```bash
cd apps/active/screenshow
cargo build --release   # binary at target/release/screenshow
cargo test              # unit tests
cargo clippy            # lint
```

The same targets are wired into Nx (`apps/active/screenshow/project.json`),
so from the repo root you can also run `nx run screenshow:build`,
`nx run screenshow:test`, etc.

### Design notes

- Single-file crate (`src/main.rs`) — winit for windows/event loop,
  softbuffer for CPU rendering, muda for native context menus, rfd for
  native file/folder pickers, rustface (SeetaFace) for face detection.
- The face-detection model (`model/seeta_fd_frontal_v1.0.bin`, BSD-2
  licensed) is embedded with `include_bytes!` — the binary is fully
  self-contained.
- Windows builds use `windows_subsystem = "windows"` so no console window
  appears on launch; stderr diagnostics are therefore invisible on Windows
  unless built without it for debugging.
- Persistent state lives in the platform config dir
  (`%APPDATA%\screenshow\` / `~/.config/screenshow/`): `prefs.json`
  (frequency weights, blacklist, menu-added/removed sources) and
  `cache.json` (image dimensions + face locations, keyed by mtime+length).

## Cross-compiling for Windows from macOS

One-time setup:

```bash
brew install rustup mingw-w64
rustup target add --toolchain <your-toolchain> x86_64-pc-windows-gnu
```

Build and deploy:

```bash
cd apps/active/screenshow
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
rustup run <your-toolchain> cargo build --release --target x86_64-pc-windows-gnu
scp target/x86_64-pc-windows-gnu/release/screenshow.exe dtop202311-lan:screenshow.exe
```

## Monorepo tooling

The repo is a pnpm workspace orchestrated by Nx, with `just` as the
command runner (`just build`, `just test`, `just lint`, `just doctor`,
`just quality` — see the `justfile` for all recipes). pnpm scripts map to
Nx: `pnpm build` → `nx run-many -t build`, and so on. Dependencies are
pinned centrally in the `catalog:` section of `pnpm-workspace.yaml`.

Note that most pnpm/Nx machinery currently serves the `web`/`ui`
skeletons; the slideshow app itself only needs Cargo.
