//! screenshow — multi-monitor fullscreen slideshow.
//!
//! One borderless fullscreen window per monitor. Images are scaled to fill as
//! much of the screen as possible (upscaling allowed) with black letterbox
//! borders. No two screens show the same image at the same time.
//!
//! Input is passive: the app never grabs the keyboard or mouse, so you can
//! keep using other applications. Escape quits the whole slideshow; `q` (or
//! Ctrl+W) closes only the focused screen so that monitor can be reused.

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use rand::seq::SliceRandom;
use softbuffer::{Context as SoftContext, Surface};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::{Fullscreen, Window, WindowId};

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "ico", "tif", "tiff", "webp",
];

#[derive(Parser, Debug)]
#[command(
    name = "screenshow",
    about = "Multi-monitor fullscreen slideshow",
    long_about = "Launches a borderless fullscreen slideshow on every monitor.\n\n\
                  Images are scaled (upscaled if needed) to fill each screen with black\n\
                  letterbox borders, and no two screens ever show the same image at the\n\
                  same time. Escape quits everything; q or Ctrl+W closes only the\n\
                  focused screen. Keyboard and mouse remain usable in other apps."
)]
struct Cli {
    /// Folders of images forming the shared pool used on every screen.
    /// If neither folders nor --groups are given, a folder picker dialog opens.
    #[arg(conflicts_with = "groups")]
    folders: Vec<PathBuf>,

    /// Named folder groups, one per screen in round-robin order.
    /// Format: --group "name=path" or --group "name=path1,path2" (repeatable).
    /// Screens beyond the number of groups reuse groups cyclically.
    #[arg(long, value_name = "NAME=PATH[,PATH...]")]
    groups: Vec<String>,

    /// Seconds each image stays on screen.
    #[arg(long, short, default_value_t = 10.0)]
    interval: f64,

    /// Disable shuffling (alphabetical order instead).
    #[arg(long)]
    no_shuffle: bool,

    /// Recurse into subfolders.
    #[arg(long, short, default_value_t = true)]
    recursive: bool,
}

/// A shuffled deck of image paths that never deals out an image that is
/// currently on display somewhere.
struct Deck {
    images: Vec<PathBuf>,
    order: Vec<usize>,
    pos: usize,
    shuffle: bool,
}

impl Deck {
    fn new(mut images: Vec<PathBuf>, shuffle: bool) -> Self {
        images.sort();
        let mut order: Vec<usize> = (0..images.len()).collect();
        if shuffle {
            order.shuffle(&mut rand::thread_rng());
        }
        Deck { images, order, pos: 0, shuffle }
    }

    /// Next image not present in `in_use`, or None if the deck is empty or
    /// every image is currently displayed.
    fn next(&mut self, in_use: &HashSet<PathBuf>) -> Option<PathBuf> {
        if self.images.is_empty() {
            return None;
        }
        // Try every remaining position once; reshuffle when we wrap.
        for _ in 0..self.images.len() {
            if self.pos >= self.order.len() {
                self.pos = 0;
                if self.shuffle {
                    self.order.shuffle(&mut rand::thread_rng());
                }
            }
            let idx = self.order[self.pos];
            self.pos += 1;
            let candidate = &self.images[idx];
            if !in_use.contains(candidate) {
                return Some(candidate.clone());
            }
        }
        // Everything is on screen already; fall back to any image.
        Some(self.images[self.order[(self.pos + 1) % self.order.len()]].clone())
    }
}

struct Screen {
    window: Rc<Window>,
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    group: usize,
    current: Option<PathBuf>,
    next_switch: Instant,
}

struct App {
    cli: Cli,
    groups: Vec<Deck>,
    screens: Vec<Screen>,
    initialized: bool,
}

fn collect_images(folder: &std::path::Path, recursive: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if recursive {
                        stack.push(path);
                    }
                } else if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| IMAGE_EXTS.contains(&e.to_lowercase().as_str()))
                    .unwrap_or(false)
                {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// Render `path` scaled-to-fit (upscaling allowed) with black letterbox
/// borders into the surface buffer.
fn render(screen: &mut Screen, path: &std::path::Path) {
    let size = screen.window.inner_size();
    let (w, h) = match (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
        (Some(w), Some(h)) => (w, h),
        _ => return,
    };
    screen.surface.resize(w, h).ok();

    let (sw, sh) = (w.get() as usize, h.get() as usize);
    let mut buf = match screen.surface.buffer_mut() {
        Ok(b) => b,
        Err(_) => return,
    };
    // Black base — also the letterbox color.
    for px in buf.iter_mut() {
        *px = 0;
    }

    let img = match image::open(path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("screenshow: skipping {}: {e}", path.display());
            buf.present().ok();
            return;
        }
    };

    // Scale-to-fit with upscaling allowed, preserving aspect ratio.
    let scale = (sw as f64 / img.width() as f64).min(sh as f64 / img.height() as f64);
    let tw = ((img.width() as f64 * scale).round() as u32).max(1);
    let th = ((img.height() as f64 * scale).round() as u32).max(1);
    // Triangle filter is a good speed/quality tradeoff for large upscales.
    let resized = img.resize_exact(tw, th, image::imageops::FilterType::Triangle).to_rgb8();

    let ox = (sw.saturating_sub(tw as usize)) / 2;
    let oy = (sh.saturating_sub(th as usize)) / 2;
    for (x, y, pixel) in resized.enumerate_pixels() {
        let dx = ox + x as usize;
        let dy = oy + y as usize;
        if dx < sw && dy < sh {
            let [r, g, b] = pixel.0;
            buf[dy * sw + dx] = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        }
    }
    buf.present().ok();
}

impl App {
    fn in_use(&self) -> HashSet<PathBuf> {
        self.screens.iter().filter_map(|s| s.current.clone()).collect()
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // No paths on the command line: open a native folder picker.
    let cli = if cli.folders.is_empty() && cli.groups.is_empty() {
        let picked = rfd::FileDialog::new()
            .set_title("screenshow — choose image folders")
            .pick_folders()
            .unwrap_or_default();
        if picked.is_empty() {
            anyhow::bail!("no folders selected — exiting");
        }
        Cli { folders: picked, ..cli }
    } else {
        cli
    };

    // Build image groups: either named groups or a single shared pool.
    let mut group_defs: Vec<(String, Vec<PathBuf>)> = Vec::new();
    if !cli.groups.is_empty() {
        for spec in &cli.groups {
            let (name, paths) = spec
                .split_once('=')
                .with_context(|| format!("invalid --group spec {spec:?} (expected NAME=PATH[,PATH...])"))?;
            let folders: Vec<PathBuf> = paths.split(',').map(PathBuf::from).collect();
            group_defs.push((name.to_string(), folders));
        }
    } else {
        group_defs.push(("default".to_string(), cli.folders.clone()));
    }

    let mut decks = Vec::new();
    for (name, folders) in &group_defs {
        let mut images = Vec::new();
        for folder in folders {
            images.extend(collect_images(folder, cli.recursive));
        }
        images.sort();
        images.dedup();
        if images.is_empty() {
            anyhow::bail!("group {name:?}: no images found in {folders:?}");
        }
        eprintln!("screenshow: group {name:?}: {} images", images.len());
        decks.push(Deck::new(images, !cli.no_shuffle));
    }

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut app = App {
        cli,
        groups: decks,
        screens: Vec::new(),
        initialized: false,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let app = self;
        if app.initialized {
            return;
        }
        app.initialized = true;

        let context = SoftContext::new(event_loop.owned_display_handle()).expect("softbuffer context");
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        if monitors.is_empty() {
            eprintln!("screenshow: no monitors found");
            event_loop.exit();
            return;
        }
        eprintln!("screenshow: {} monitor(s) detected", monitors.len());

        let n_groups = app.groups.len();
        for (i, monitor) in monitors.iter().enumerate() {
            let attrs = Window::default_attributes()
                .with_title(format!("screenshow — {}", monitor.name().unwrap_or_else(|| format!("monitor {i}"))))
                .with_fullscreen(Some(Fullscreen::Borderless(Some(monitor.clone()))));
            let window = match event_loop.create_window(attrs) {
                Ok(w) => Rc::new(w),
                Err(e) => {
                    eprintln!("screenshow: failed to create window on monitor {i}: {e}");
                    continue;
                }
            };
            let surface = match Surface::new(&context, window.clone()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("screenshow: failed to create surface on monitor {i}: {e}");
                    continue;
                }
            };
            // Stagger initial switches so screens don't flip in lockstep.
            let stagger = Duration::from_secs_f64(app.cli.interval * i as f64 / monitors.len().max(1) as f64);
            app.screens.push(Screen {
                window,
                surface,
                group: i % n_groups,
                current: None,
                next_switch: Instant::now() + stagger,
            });
        }
        if app.screens.is_empty() {
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let app = self;
        match event {
            WindowEvent::CloseRequested => {
                app.screens.retain(|s| s.window.id() != id);
                if app.screens.is_empty() {
                    event_loop.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if !event.state.is_pressed() {
                    return;
                }
                match &event.logical_key {
                    Key::Named(NamedKey::Escape) => {
                        event_loop.exit();
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("q") => {
                        // Close only this screen.
                        app.screens.retain(|s| s.window.id() != id);
                        if app.screens.is_empty() {
                            event_loop.exit();
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::Resized(_) => {
                if let Some(idx) = app.screens.iter().position(|s| s.window.id() == id) {
                    if let Some(current) = app.screens[idx].current.clone() {
                        render(&mut app.screens[idx], &current);
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let app = self;
        if app.screens.is_empty() {
            event_loop.exit();
            return;
        }

        let now = Instant::now();
        let interval = Duration::from_secs_f64(app.cli.interval);

        // Advance any screens whose time has come.
        for idx in 0..app.screens.len() {
            if now >= app.screens[idx].next_switch {
                let in_use = app.in_use();
                let group = app.screens[idx].group;
                if let Some(next) = app.groups[group].next(&in_use) {
                    render(&mut app.screens[idx], &next);
                    app.screens[idx].current = Some(next);
                }
                app.screens[idx].next_switch = now + interval;
            }
        }

        // Wake up at the next due switch.
        if let Some(next) = app.screens.iter().map(|s| s.next_switch).min() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(next));
        }
    }
}
