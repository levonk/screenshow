# screenshow

screenshow turns every connected monitor into a fullscreen photo slideshow.
Point it at one or more folders of images and it opens a borderless
fullscreen window on each screen, cycling through your pictures. It is
designed to run quietly in the background of a machine you keep using:
the keyboard and mouse are never captured, and other windows can always
be raised above the slideshow.

Runs on Windows and macOS (Linux partially — see
[Platform notes](#platform-notes)).

## Getting started

### Running without arguments

The easiest way to start: launch `screenshow` with no arguments at all.
A native folder picker opens — select one or more folders of photos and
the slideshow starts on every monitor.

### Command line

```bash
# Shared pool of images across all screens, 10s per image (default)
screenshow ~/Pictures/wallpapers

# Several folders merged into one pool, 5 seconds per image
screenshow ~/Pictures/nature ~/Pictures/space -i 5

# Different folder groups on different monitors (round-robin)
screenshow --groups "nature=~/pics/nature" --groups "space=~/pics/space"

# Alphabetical order instead of shuffle
screenshow ~/Pictures --no-shuffle

# Turn off aspect-ratio matching (see below)
screenshow ~/Pictures --no-aspect-match
```

Non-recursive scanning (top-level folder only): `--recursive=false`.

### Building from source

You need a Rust toolchain ([rustup](https://rustup.rs)). Then:

```bash
cd apps/active/screenshow
cargo build --release
# binary is at target/release/screenshow (.exe on Windows)
```

## What you see

- One fullscreen window per monitor, black letterbox borders when the
  image doesn't match the screen shape.
- No two screens ever show the same image at the same time.
- Screens flip at staggered times, not in lockstep.
- Upscaling is allowed, so small images still fill the screen.

## Controls

The slideshow never grabs input — all interaction is optional.

| Input | Effect |
|-------|--------|
| `Escape` | Quit the whole slideshow |
| `q` or closing the window | Close just that screen (freeing the monitor) |
| `Space` | Skip to the next image on that screen |
| **Right-click** | Open the context menu |

### Context menu

Right-clicking any screen offers:

- **Next image** / **Pause this screen**
- **Speed** — 2× faster/slower, or presets from 2 seconds to 5 minutes
  (per screen)
- **Frequency of this image** — show it more/less often, or never show
  it again. Weights and the blacklist are remembered across runs.
- **Fit mode** — see below
- **Sources** — add folders or individual pictures to this screen's pool,
  or remove them again. Changes take effect immediately and are remembered
  across runs (they layer on top of the command-line folders; to hide one
  picture that comes from a folder, use *Frequency of this image → Never
  show again* instead)
- **Reveal in file manager**, **Copy image path**
- **Rescan folders** — pick up images added since launch
- **Minimize this screen**, **Close this screen**, **Quit**

### Fit modes

| Mode | Behavior |
|------|----------|
| Fit with black borders (default) | Whole image visible, letterboxed |
| Fill screen (crop) | Scales to cover, center-crops the overflow |
| Fill, keep people in frame | Like fill, but the crop shifts so detected people are never cut off |

Smart fill uses face detection (the SeetaFace engine, running locally in
a background thread) to find people and slides the crop window — staying
as close to center as possible — so faces and bodies stay in frame.
Photos without people get the normal centered crop. Detection is
frontal-face based, so profile shots may be treated as "no people".

## Smart behavior

### Aspect-ratio matching

In shuffle mode, wide images prefer wide monitors and tall images prefer
tall ones. It's a strong preference, not a rule — a mismatched image is
roughly 10× less likely, never excluded — so small image pools still
work everywhere. Disable with `--no-aspect-match`.

### Preferences and cache

screenshow writes two files to its config directory
(`%APPDATA%\screenshow\` on Windows, `~/.config/screenshow/` on macOS/Linux):

- **`prefs.json`** — your per-image frequency weights and blacklist, plus
  any folders/pictures you added or removed through the Sources menu.
  Human-readable; edit or delete it any time (deleting it restores the
  plain command-line folders).
- **`cache.json`** — image dimensions and face locations, keyed by file
  modification time. Face detection costs a moment of background CPU per
  image; this cache means that cost is paid once per image ever, not
  once per run. Safe to delete — it just gets rebuilt.

Both are written by the app only; nothing is ever sent anywhere.
Face detection runs entirely on your machine.

### Monitor power cycles

If a monitor powers off and back on (or is reconnected), screenshow
notices within a couple of seconds and restores itself: fullscreen
re-asserted, minimized screens restored, newly connected monitors get
their own slideshow window. Slideshow windows are never "always on top"
— you can raise any other window above them at any time.

## Platform notes

- **Windows**: fully supported. Single self-contained `.exe` — no
  installer, no dependencies.
- **macOS**: fully supported.
- **Linux/BSD**: slideshow works; the right-click context menu is not
  yet available.

## Supported formats

PNG, JPEG, GIF (first frame), BMP, ICO, TIFF, WebP.
Video and document support are planned.

## Troubleshooting

- **The slideshow is in the way of something** — raise your window above
  it (the slideshow is never always-on-top), minimize that screen from
  the context menu, or press `q` to close just that screen.
- **An image you dislike keeps coming back** — right-click → Frequency
  of this image → Never show again.
- **New photos aren't appearing** — right-click → Rescan folders.
- **Smart crop doesn't seem to notice the people** — detection looks for
  frontal faces of reasonable size; profile shots and tiny faces in
  large crowds can be missed. The image then gets a normal centered crop.

## For developers

Building, testing, cross-compiling for Windows, and the monorepo layout
are documented in [docs/development.md](docs/development.md).
The application source lives in [`apps/active/screenshow`](apps/active/screenshow).

## License

MIT License - see LICENSE file for details.
