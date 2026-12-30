# screenshow

**screenshow turns every connected monitor into a fullscreen photo
slideshow.** Point it at your picture folders — or just launch it and pick
folders in the dialog — and each screen gets its own borderless slideshow
that stays politely in the background: input is never grabbed, other
windows can always be raised above it, and it restores itself when
monitors power off and on.

## For users: running the slideshow

The full user guide — running, controls, context menu, fit modes
(including people-aware smart crop), aspect-ratio matching, config files,
and troubleshooting — lives with the app:

**[apps/active/screenshow/README.md](apps/active/screenshow/README.md)**

Quick version:

```bash
screenshow ~/Pictures/wallpapers -i 5   # or just: screenshow   (folder picker opens)
```

Right-click any screen for options; `Escape` quits; `Space` skips an image.

## Feature overview

`apps/active/screenshow` is a cross-platform (Windows-first) Rust application.

### Features

- Detects all monitors and opens one fullscreen window per screen
- Images scaled to fill each screen — upscaling allowed — with black
  letterbox borders preserving aspect ratio
- No two screens ever show the same image at the same time
- Multiple folder groups can be assigned to different screens round-robin
- Passive input: keyboard and mouse stay usable in other applications
- `Escape` quits the entire slideshow; `q` closes only the focused screen
  (freeing that monitor for other use); closing a window also frees its screen
- `Space` skips to the next image on the focused screen
- **Right-click context menu** on any screen: next image, pause/resume,
  per-screen speed (2× faster/slower, presets from 2s to 5min), per-image
  frequency weights (show more/less often — persisted across runs in
  `%APPDATA%/screenshow/prefs.json`), "never show again" blacklist
  (also persisted), fit/fill modes, reveal in file manager, copy image path,
  rescan folders, minimize/close this screen, quit. Fit modes: letterbox,
  fill (center-crop), and smart fill — fills the screen but shifts the crop
  window so detected people stay in frame (face detection runs in a
  background thread, results cached in `%APPDATA%/screenshow/cache.json`)
- **Aspect-ratio matching**: in shuffle mode, wide images prefer wide
  monitors and tall images prefer tall monitors (never a hard rule — a
  mismatched image is just less likely). Disable with `--no-aspect-match`
- **Monitor power-cycle recovery**: screens are regular fullscreen windows
  (never always-on-top, so you can raise other windows above them), but when
  the monitor set changes — power off/on, reconnect — every screen is
  re-asserted as borderless fullscreen, raised once in z-order without
  stealing focus, unminimized, and reconnected monitors get new windows
- Staggered per-screen timing so screens do not flip in lockstep
- Supported formats: PNG, JPEG, GIF, BMP, ICO, TIFF, WebP
  (video and document support planned)

### Usage

See the [user guide](apps/active/screenshow/README.md) for full usage,
controls, and configuration. Build with `cargo build --release` or
`nx run screenshow:build`.

### Cross-compiling for Windows from macOS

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

## Quick Start

This is a pnpm-based monorepo powered by Nx for build orchestration, caching, and task running.

### Prerequisites

- Node.js 18.0.0 or higher
- pnpm 8.0.0 or higher

### Installation

```bash
# Install dependencies
pnpm install

# Setup git hooks
pnpm prepare
```

### Development

```bash
# Start all apps in development mode
pnpm dev

# Start specific app
pnpm nx dev web
```

### Building

```bash
# Build all packages and apps
pnpm build

# Build specific package
pnpm nx build ui
```

### Testing

```bash
# Run all tests
pnpm test

# Run unit tests only
pnpm test:unit

# Run integration tests
pnpm test:integration

# Run E2E tests
pnpm test:e2e

# Generate coverage reports
pnpm test:coverage
```

### Code Quality

```bash
# Lint all packages
pnpm lint

# Fix linting issues
pnpm lint:fix

# Type checking
pnpm typecheck

# Format code
pnpm format

# Check formatting
pnpm format:check
```

## Project Structure

```
screenshow/
├── apps/                    # Applications (Next.js, Express, etc.)
│   └── web/                # Web application
│       └── project.json    # Nx project config (build/dev/test/lint targets)
├── packages/               # Shared packages and utilities
│   └── ui/                 # UI components
│       └── project.json    # Nx project config (build/test/lint targets)
├── nx.json                 # Nx workspace configuration (plugins, caching, target defaults)
├── pnpm-workspace.yaml     # pnpm workspace configuration
└── package.json            # Root package configuration
```

## Technologies

- **Package Manager**: pnpm
- **Build System**: Nx
- **Language**: TypeScript
- **Linting**: ESLint + Prettier
- **Testing**: Vitest
- **Git Hooks**: Husky + lint-staged
- **Version Management**: Changesets

## Adding New Packages

### Adding an Application

```bash
# Generate a new Next.js app
pnpm nx g @nx/next:app apps/active/my-app

# Or manually:
mkdir -p apps/active/my-app
cd apps/active/my-app
pnpm init
# Add a project.json with Nx targets (see apps/active/web/project.json for reference)
```

### Adding a Shared Package

```bash
# Generate a new JS library
pnpm nx g @nx/js:lib packages/active/my-package

# Or manually:
mkdir -p packages/active/my-package
cd packages/active/my-package
pnpm init
# Add a project.json with Nx targets (see packages/active/ui/project.json for reference)
```

## Dependency Management

### Adding Dependencies

```bash
# Add to specific package
pnpm --filter <package-name> add <dependency>

# Add to all packages
pnpm -r add <dependency>

# Add dev dependency
pnpm --filter <package-name> add -D <dependency>
```

### Internal Dependencies

```bash
# Add internal package dependency
pnpm --filter <package-name> add <internal-package>@workspace:*
```

## Deployment

### Build for Production

```bash
# Build all packages
pnpm build

# Build specific app
pnpm nx build <app-name>
```

### Version Management

This monorepo uses Changesets for version management:

```bash
# Add changeset
pnpm changeset

# Version packages
pnpm version-packages

# Release packages
pnpm release
```

## Testing Strategy

- **Unit Tests**: Fast tests for individual functions and components
- **Integration Tests**: Tests for package interactions
- **E2E Tests**: End-to-end application tests

## Available Scripts

| Script | Description |
|--------|-------------|
| `pnpm dev` | Start all apps in development mode |
| `pnpm build` | Build all packages and apps |
| `pnpm lint` | Lint all packages |
| `pnpm lint:fix` | Fix linting issues |
| `pnpm test` | Run all tests |
| `pnpm test:unit` | Run unit tests only |
| `pnpm test:integration` | Run integration tests |
| `pnpm test:e2e` | Run E2E tests |
| `pnpm test:coverage` | Generate coverage reports |
| `pnpm typecheck` | Type check all packages |
| `pnpm format` | Format code |
| `pnpm format:check` | Check formatting |
| `pnpm clean` | Clean build artifacts |
| `pnpm clean:hard` | Clean everything including node_modules |

## Contributing

1. Fork the repository
2. Create a feature branch
3. Make your changes
4. Run tests and linting
5. Submit a pull request

## License

MIT License - see LICENSE file for details.
