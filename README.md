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

- One fullscreen window per monitor by default, with black letterbox borders
  when the image doesn't match the screen shape. Any screen can independently
  be switched to a resizable window.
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
- **Window size** — fullscreen or windowed at 90%, 75%, 50%, or 33% of the
  monitor. Windowed screens have normal titlebars and can also be moved and
  resized freely with the mouse.
- **After display power-save** — choose whether that screen returns to
  fullscreen after a monitor power-cycle, or keeps its windowed size and
  position. You can also choose whether recovery maintains the desktop's
  existing z-order (the default) or always raises the slideshow on top once.
- **Empty space** — black letterbox bars, or no bars by shrinking the window
  around the image.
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
| Fill screen/window (crop) | Scales to cover, center-crops the overflow |
| Fill, keep people in frame | Like fill, but the crop shifts so detected people are never cut off |

Smart fill uses face detection (the SeetaFace engine, running locally in
a background thread) to find people and slides the crop window — staying
as close to center as possible — so faces and bodies stay in frame.
Photos without people get the normal centered crop. Detection is
frontal-face based, so profile shots may be treated as "no people".

### Windowed mode and empty space

Window size is controlled independently on each screen. The preset sizes are
starting points; once windowed, the titlebar and window edges work normally,
so any size and position can be chosen.

In letterbox mode, **Empty space → No bars — shrink window to image** treats
your chosen window dimensions as a bounding box and resizes the actual window
to the largest image-shaped rectangle inside it. Selecting it while fullscreen
first turns that screen into a window, since a fullscreen window necessarily
covers everything behind it. The desktop and other windows
visible around it are genuinely outside the slideshow window — this is not
transparency — so clicks there go to the window or desktop underneath as usual.
The image itself still receives right-clicks and keyboard input when focused.
Fill modes already cover the whole window and therefore have no empty bars.

This geometry work happens only when an image or window size changes. There is
no transparent compositing layer, global mouse hook, or continuous screen
capture, so the feature adds no meaningful steady-state CPU or GPU load.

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
notices within a couple of seconds and restores itself. By default it
re-asserts fullscreen, matching the original behavior. The per-screen
**After display power-save** menu can instead keep the remembered windowed
size and position. Recovery maintains the desktop's existing z-order by
default, so windows that were covering the slideshow are not buried when a
monitor turns back on. The per-screen **After display power-save** menu has
an **Always reset by coming on top** option for the opposite behavior: it
raises the slideshow once during recovery, without making it always-on-top.
Minimized screens are restored, and newly connected monitors get their own
slideshow window. Even when raised once, slideshow windows are never
"always on top" — you can raise any other window above them at any time.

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
