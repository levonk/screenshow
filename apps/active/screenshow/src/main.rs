#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! screenshow — multi-monitor fullscreen slideshow.
//!
//! One borderless fullscreen window per monitor by default; each screen can
//! independently become a resizable window. Images are scaled to fill as much
//! of the screen or window as possible (upscaling allowed), optionally with
//! black letterbox borders. No two screens show the same image at the same time.
//!
//! Input is passive: the app never grabs the keyboard or mouse, so you can
//! keep using other applications. Escape quits the whole slideshow; `q` (or
//! Ctrl+W) closes only the focused screen so that monitor can be reused.
//!
//! Right-click any screen for a context menu: next image, pause, per-screen
//! speed, per-image frequency weights and blacklisting (persisted across
//! runs), fit/fill modes, window sizing and power recovery behavior, reveal
//! in file manager, copy path, minimize/close the screen, or quit.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::Parser;
use muda::{ContextMenu, MenuItem, PredefinedMenuItem, Submenu};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use softbuffer::{Context as SoftContext, Surface};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::keyboard::{Key, NamedKey};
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
                  focused screen. Right-click a screen for options (speed, frequency\n\
                  weights, blacklist, fit modes, and more). Keyboard and mouse remain\n\
                  usable in other apps."
)]
struct Cli {
    /// Folders of images forming the shared pool used on every screen.
    /// If neither folders nor --groups are given, a folder picker dialog opens.
    #[arg(conflicts_with = "groups")]
    folders: Vec<PathBuf>,

    /// Named folder groups, one per screen in round-robin order.
    /// Format: --groups "name=path" or --groups "name=path1,path2" (repeatable).
    /// Screens beyond the number of groups reuse groups cyclically.
    #[arg(long, value_name = "NAME=PATH[,PATH...]")]
    groups: Vec<String>,

    /// Seconds each image stays on screen.
    #[arg(long, short, default_value_t = 10.0)]
    interval: f64,

    /// Disable shuffling (alphabetical order instead; frequency weights ignored).
    #[arg(long)]
    no_shuffle: bool,

    /// Recurse into subfolders.
    #[arg(long, short, default_value_t = true)]
    recursive: bool,

    /// Disable aspect-ratio matching (by default, wide images prefer wide
    /// monitors and tall images prefer tall monitors in shuffle mode).
    #[arg(long)]
    no_aspect_match: bool,
}

// ---------------------------------------------------------------------------
// Persistent per-image preferences (weights + blacklist)
// ---------------------------------------------------------------------------

/// Per-group source adjustments made through the context menu, persisted
/// and re-applied on top of the command-line folders at startup.
#[derive(Default, Clone, Serialize, Deserialize)]
struct SourceDelta {
    /// folders added via the menu (beyond the command-line ones)
    #[serde(default)]
    added_folders: Vec<String>,
    /// command-line folders removed via the menu
    #[serde(default)]
    removed_folders: Vec<String>,
    /// individual image files added via the menu
    #[serde(default)]
    added_images: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Prefs {
    /// path string → frequency multiplier (absent = 1.0)
    #[serde(default)]
    weights: HashMap<String, f64>,
    /// path strings never shown again
    #[serde(default)]
    blacklisted: HashSet<String>,
    /// group name → source adjustments
    #[serde(default)]
    sources: HashMap<String, SourceDelta>,
}

impl Prefs {
    fn path() -> PathBuf {
        let base = if cfg!(windows) {
            std::env::var("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."))
        } else {
            std::env::var("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    std::env::var("HOME")
                        .map(|h| PathBuf::from(h).join(".config"))
                        .unwrap_or_else(|_| PathBuf::from("."))
                })
        };
        base.join("screenshow").join("prefs.json")
    }

    fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            std::fs::write(&path, json).ok();
        }
    }

    fn weight(&self, path: &Path) -> f64 {
        self.weights
            .get(&path.to_string_lossy().into_owned())
            .copied()
            .unwrap_or(1.0)
    }

    fn adjust_weight(&mut self, path: &Path, factor: f64) {
        let key = path.to_string_lossy().into_owned();
        let w = (self.weight(path) * factor).clamp(1.0 / 64.0, 64.0);
        if (w - 1.0).abs() < f64::EPSILON {
            self.weights.remove(&key);
        } else {
            self.weights.insert(key, w);
        }
        self.save();
    }

    fn reset_weight(&mut self, path: &Path) {
        self.weights.remove(&path.to_string_lossy().into_owned());
        self.save();
    }

    fn blacklist(&mut self, path: &Path) {
        self.blacklisted.insert(path.to_string_lossy().into_owned());
        self.save();
    }

    fn is_blacklisted(&self, path: &Path) -> bool {
        self.blacklisted
            .contains(&path.to_string_lossy().into_owned())
    }

    fn source_delta(&mut self, group: &str) -> &mut SourceDelta {
        self.sources.entry(group.to_string()).or_default()
    }

    /// Record a folder added through the menu. If it was previously
    /// removed, the removal is simply cancelled.
    fn add_folder(&mut self, group: &str, path: &Path) {
        let key = path.to_string_lossy().into_owned();
        let d = self.source_delta(group);
        if let Some(pos) = d.removed_folders.iter().position(|f| f == &key) {
            d.removed_folders.remove(pos);
        } else if !d.added_folders.contains(&key) {
            d.added_folders.push(key);
        }
        self.save();
    }

    /// Record a folder removed through the menu. Folders the user added
    /// earlier just drop out of the added list; command-line folders are
    /// remembered as removed.
    fn remove_folder(&mut self, group: &str, path: &Path, was_added: bool) {
        let key = path.to_string_lossy().into_owned();
        let d = self.source_delta(group);
        if was_added {
            d.added_folders.retain(|f| f != &key);
        } else if !d.removed_folders.contains(&key) {
            d.removed_folders.push(key);
        }
        self.save();
    }

    fn add_images(&mut self, group: &str, paths: &[PathBuf]) {
        let d = self.source_delta(group);
        for p in paths {
            let key = p.to_string_lossy().into_owned();
            if !d.added_images.contains(&key) {
                d.added_images.push(key);
            }
        }
        self.save();
    }

    fn remove_added_image(&mut self, group: &str, path: &Path) {
        let key = path.to_string_lossy().into_owned();
        self.source_delta(group).added_images.retain(|f| f != &key);
        self.save();
    }

    /// Effective folder list for a group: command-line folders plus
    /// menu-added ones, minus menu-removed ones.
    fn effective_folders(&self, group: &str, cli_folders: &[PathBuf]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = cli_folders.to_vec();
        if let Some(d) = self.sources.get(group) {
            for f in &d.added_folders {
                let p = PathBuf::from(f);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
            out.retain(|p| {
                !d.removed_folders
                    .contains(&p.to_string_lossy().into_owned())
            });
        }
        out
    }

    fn effective_added_images(&self, group: &str) -> Vec<PathBuf> {
        self.sources
            .get(group)
            .map(|d| d.added_images.iter().map(PathBuf::from).collect())
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Per-image info cache: dimensions + detected faces
// ---------------------------------------------------------------------------

/// Face rectangle in original-image pixel coordinates.
type FaceRect = [u32; 4]; // x, y, w, h

#[derive(Clone, Serialize, Deserialize)]
struct ImgInfo {
    width: u32,
    height: u32,
    #[serde(default)]
    faces: Vec<FaceRect>,
    /// mtime (secs since epoch) + file length when scanned; used to
    /// invalidate stale entries.
    #[serde(default)]
    mtime: u64,
    #[serde(default)]
    len: u64,
}

impl ImgInfo {
    fn aspect(&self) -> f64 {
        self.width as f64 / self.height.max(1) as f64
    }
}

fn cache_path() -> PathBuf {
    let p = Prefs::path();
    p.parent().unwrap_or(Path::new(".")).join("cache.json")
}

fn load_info_cache() -> HashMap<PathBuf, ImgInfo> {
    match std::fs::read_to_string(cache_path()) {
        Ok(text) => serde_json::from_str::<HashMap<String, ImgInfo>>(&text)
            .map(|m| m.into_iter().map(|(k, v)| (PathBuf::from(k), v)).collect())
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    }
}

fn save_info_cache(cache: &HashMap<PathBuf, ImgInfo>) {
    let m: HashMap<String, ImgInfo> = cache
        .iter()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.clone()))
        .collect();
    if let Ok(json) = serde_json::to_string(&m) {
        std::fs::write(cache_path(), json).ok();
    }
}

fn file_stamp(path: &Path) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(md) => {
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (mtime, md.len())
        }
        Err(_) => (0, 0),
    }
}

/// Detect faces in `img` (already decoded). Returns rectangles in the
/// image's own pixel coordinates.
fn detect_faces(img: &image::DynamicImage, detector: &dyn rustface::Detector) -> Vec<FaceRect> {
    // Downscale so detection is fast; faces shrink with the image, and
    // rustface misses faces under ~40px, so don't shrink too aggressively.
    let (w, h) = (img.width(), img.height());
    let long = w.max(h);
    let scaled = if long > 1024 {
        let k = 1024.0 / long as f64;
        img.resize_exact(
            (w as f64 * k).round().max(1.0) as u32,
            (h as f64 * k).round().max(1.0) as u32,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img.clone()
    };
    let k = scaled.width() as f64 / w as f64; // scale factor original→scaled
    let luma = scaled.to_luma8();
    let (sw, sh) = luma.dimensions();

    let data = rustface::ImageData::new(luma.as_raw(), sw, sh);
    detector
        .detect(&data)
        .iter()
        .map(|f| {
            let b = f.bbox();
            [
                (b.x() as f64 / k).round() as u32,
                (b.y() as f64 / k).round() as u32,
                (b.width() as f64 / k).round() as u32,
                (b.height() as f64 / k).round() as u32,
            ]
        })
        .collect()
}

/// Background scan worker: receives batches of paths on `job_rx`, probes
/// dimensions and detects faces (skipping entries already fresh in the
/// persisted cache), and sends results back on `result_tx`.
fn scan_worker(job_rx: mpsc::Receiver<Vec<PathBuf>>, result_tx: mpsc::Sender<(PathBuf, ImgInfo)>) {
    static MODEL_BYTES: &[u8] = include_bytes!("../model/seeta_fd_frontal_v1.0.bin");
    let detector = rustface::read_model(MODEL_BYTES).ok().map(|m| {
        let mut d = rustface::create_detector_with_model(m);
        d.set_score_thresh(2.0);
        d.set_min_face_size(24);
        d
    });
    let mut done: HashSet<PathBuf> = HashSet::new();
    let mut cache = load_info_cache();
    while let Ok(paths) = job_rx.recv() {
        for path in paths {
            if done.contains(&path) {
                continue;
            }
            let (mtime, len) = file_stamp(&path);
            if len == 0 {
                continue; // unreadable / gone
            }
            if let Some(info) = cache.get(&path) {
                if info.mtime == mtime && info.len == len {
                    done.insert(path.clone());
                    if result_tx.send((path.clone(), info.clone())).is_err() {
                        return;
                    }
                    continue;
                }
            }
            done.insert(path.clone());
            let width_height = image::image_dimensions(&path).ok();
            let Some((width, height)) = width_height else {
                continue;
            };
            // Decode once for face detection; skip absurdly large decodes.
            let faces = match (image::open(&path), &detector) {
                (Ok(img), Some(d)) => detect_faces(&img, d.as_ref()),
                _ => Vec::new(),
            };
            let info = ImgInfo {
                width,
                height,
                faces,
                mtime,
                len,
            };
            cache.insert(path.clone(), info.clone());
            if result_tx.send((path, info)).is_err() {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Deck of images
// ---------------------------------------------------------------------------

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
        Deck {
            images,
            order,
            pos: 0,
            shuffle,
        }
    }

    /// Next image that is neither blacklisted nor currently displayed,
    /// sampled proportionally to per-image frequency weights (shuffle mode)
    /// or in sequence (ordered mode). In shuffle mode, weights are further
    /// multiplied by an aspect-ratio similarity score so that wide images
    /// prefer wide screens and tall images prefer tall screens (when
    /// `aspect_match` is on and dimensions are known).
    fn next(
        &mut self,
        in_use: &HashSet<PathBuf>,
        prefs: &Prefs,
        aspect: f64,
        info: &HashMap<PathBuf, ImgInfo>,
        aspect_match: bool,
    ) -> Option<PathBuf> {
        if self.images.is_empty() {
            return None;
        }
        let available: Vec<&PathBuf> = self
            .images
            .iter()
            .filter(|p| !in_use.contains(*p) && !prefs.is_blacklisted(p))
            .collect();
        if available.is_empty() {
            return None;
        }
        if !self.shuffle {
            // Ordered mode: walk the sorted list from current pos.
            for _ in 0..self.images.len() {
                if self.pos >= self.order.len() {
                    self.pos = 0;
                }
                let idx = self.order[self.pos];
                self.pos += 1;
                let candidate = self.images[idx].clone();
                if !in_use.contains(&candidate) && !prefs.is_blacklisted(&candidate) {
                    return Some(candidate);
                }
            }
            return None;
        }
        // Weighted random sampling. Aspect similarity (1.0 = same ratio)
        // is squared, so a portrait image on a widescreen is ~10× less
        // likely than a matching landscape one, without ever being excluded.
        let weights: Vec<f64> = available
            .iter()
            .map(|p| {
                let mut w = prefs.weight(p);
                if aspect_match {
                    if let Some(ii) = info.get(*p) {
                        let a = ii.aspect();
                        let sim = if a > aspect { aspect / a } else { a / aspect };
                        w *= sim * sim;
                    }
                }
                w
            })
            .collect();
        let total: f64 = weights.iter().sum();
        let mut pick = rand::random::<f64>() * total;
        for (img, w) in available.iter().zip(weights.iter()) {
            pick -= w;
            if pick <= 0.0 {
                return Some((*img).clone());
            }
        }
        Some((*available.last().unwrap()).clone())
    }
}

// ---------------------------------------------------------------------------
// Screens
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum FitMode {
    /// Scale-to-fit with black letterbox borders.
    Letterbox,
    /// Scale-to-cover, center-cropping the overflow.
    Fill,
    /// Scale-to-cover, but shift the crop window so detected faces/people
    /// stay in frame whenever possible.
    SmartFill,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerRecovery {
    /// Existing behavior: after a display power-cycle every screen becomes
    /// borderless fullscreen again, even if it had been windowed.
    RestoreFullscreen,
    /// Keep the geometry the screen had before the power-cycle. Windowed
    /// screens are restored to their remembered size and position.
    KeepLayout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerZOrder {
    /// Leave the recovered window where the desktop already places it. This is
    /// the default so unrelated windows that were above the slideshow do not
    /// get buried merely because a monitor powered back on.
    Maintain,
    /// Raise the slideshow once after recovery, for users who want the images
    /// to become visible again even when other windows are covering them.
    RaiseOnTop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptySpaceMode {
    /// Fill unused letterbox space inside the window with black.
    BlackBars,
    /// Avoid unused space by resizing the window to the image's aspect ratio.
    /// This is deliberately not compositor transparency: the window really is
    /// only as large as the image, so clicks outside it reach windows behind.
    RevealBehind,
}

struct Screen {
    window: Rc<Window>,
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    group: usize,
    current: Option<PathBuf>,
    next_switch: Instant,
    interval: f64,
    paused: bool,
    fit: FitMode,
    cursor: (f64, f64),
    monitor_index: usize,
    minimized_by_user: bool,
    fullscreen: bool,
    windowed_size: (u32, u32),
    windowed_position: Option<(i32, i32)>,
    stable_windowed_size: (u32, u32),
    stable_windowed_position: Option<(i32, i32)>,
    power_recovery: PowerRecovery,
    power_z_order: PowerZOrder,
    empty_space: EmptySpaceMode,
    pending_windowed_size: Option<(u32, u32)>,
    geometry_lock_until: Option<Instant>,
}

struct App {
    cli: Cli,
    group_names: Vec<String>,
    folders_per_group: Vec<Vec<PathBuf>>,
    extra_images_per_group: Vec<Vec<PathBuf>>,
    groups: Vec<Deck>,
    screens: Vec<Screen>,
    prefs: Prefs,
    menu_window: Option<WindowId>,
    initialized: bool,
    monitor_sig: Vec<String>,
    last_monitor_check: Instant,
    info: HashMap<PathBuf, ImgInfo>,
    info_rx: mpsc::Receiver<(PathBuf, ImgInfo)>,
    scan_tx: mpsc::Sender<Vec<PathBuf>>,
    last_cache_save: Instant,
    cache_dirty: bool,
}

fn collect_images(folder: &Path, recursive: bool) -> Vec<PathBuf> {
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

/// Crop a region out of an RGB8 image and resize it in a single pass with
/// Lanczos3 (SIMD-accelerated). The crop is in original-image coordinates
/// and applied before resampling, so pixels outside the crop never cost
/// anything.
fn resize_crop(
    img: &image::RgbImage,
    crop: (f64, f64, f64, f64), // left, top, width, height in source pixels
    dw: u32,
    dh: u32,
) -> Option<Vec<u8>> {
    use fast_image_resize as fr;
    let src =
        fr::images::ImageRef::new(img.width(), img.height(), img.as_raw(), fr::PixelType::U8x3)
            .ok()?;
    let mut dst = fr::images::Image::new(dw, dh, fr::PixelType::U8x3);
    let opts = fr::ResizeOptions::new()
        .crop(crop.0, crop.1, crop.2, crop.3)
        .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3));
    fr::Resizer::new().resize(&src, &mut dst, &opts).ok()?;
    Some(dst.into_vec())
}

/// Given the crop overflow along one axis (`overflow` = scaled image size
/// minus screen size, positive when cropping occurs), the centered crop
/// offset, and the [lo, hi] span that must stay visible (in scaled-image
/// coordinates, people bounding box expanded), pick the crop offset that
/// keeps the span in frame, staying as close to center as possible.
fn smart_offset(screen_len: i64, scaled_len: i64, need_lo: i64, need_hi: i64) -> i64 {
    let centered = (screen_len - scaled_len) / 2; // <= 0 (offset of image wrt screen)
    if scaled_len <= screen_len {
        return centered;
    }
    // The visible window in image coordinates is [-off, -off + screen_len].
    // We need -off <= need_lo and -off + screen_len >= need_hi.
    if need_hi - need_lo <= screen_len {
        // Feasible: offset x must satisfy x <= -need_lo... solve for off:
        // off <= -need_lo  → no wait: -off <= need_lo → off >= -need_lo
        // -off + screen_len >= need_hi → off <= screen_len - need_hi
        let lo = -need_lo; // minimum offset... careful: off is negative or zero
        let hi = screen_len - need_hi;
        // valid range is [lo, hi] intersected with [screen_len - scaled_len, 0]
        let lo = lo.max(screen_len - scaled_len);
        let hi = hi.min(0);
        if lo <= hi {
            return centered.clamp(lo, hi);
        }
    }
    // Span wider than the screen: center on the people instead of the image.
    let people_center = (need_lo + need_hi) / 2;
    let off = screen_len / 2 - people_center;
    off.clamp(screen_len - scaled_len, 0)
}

fn clamp_dimension(value: f64, upper: u32) -> u32 {
    (value.round() as u32).clamp(1, upper.max(1))
}

/// Largest rectangle with the image's aspect ratio that fits inside
/// `(max_w, max_h)`. Upscaling is allowed, matching letterbox rendering.
fn fit_within(img_w: u32, img_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if img_w == 0 || img_h == 0 || max_w == 0 || max_h == 0 {
        return (max_w.max(1), max_h.max(1));
    }
    let scale = (max_w as f64 / img_w as f64).min(max_h as f64 / img_h as f64);
    (
        clamp_dimension(img_w as f64 * scale, max_w),
        clamp_dimension(img_h as f64 * scale, max_h),
    )
}

fn default_windowed_size(monitor: &winit::monitor::MonitorHandle) -> (u32, u32) {
    let size = monitor.size();
    (
        ((size.width as f64 * 0.75).round() as u32).clamp(320, size.width.max(320)),
        ((size.height as f64 * 0.75).round() as u32).clamp(240, size.height.max(240)),
    )
}

fn centered_window_position(
    monitor: &winit::monitor::MonitorHandle,
    size: (u32, u32),
) -> (i32, i32) {
    let monitor_pos = monitor.position();
    let monitor_size = monitor.size();
    (
        monitor_pos.x + (monitor_size.width as i32 - size.0 as i32) / 2,
        monitor_pos.y + (monitor_size.height as i32 - size.1 as i32) / 2,
    )
}

fn apply_windowed_geometry(screen: &mut Screen, size: (u32, u32), position: Option<(i32, i32)>) {
    screen.fullscreen = false;
    screen.window.set_fullscreen(None);
    screen.window.set_decorations(true);
    screen.window.set_resizable(true);
    screen.pending_windowed_size = Some(size);
    screen.geometry_lock_until = Some(Instant::now() + Duration::from_millis(700));
    let _ = screen
        .window
        .request_inner_size(winit::dpi::PhysicalSize::new(size.0, size.1));
    if let Some((x, y)) = position {
        screen
            .window
            .set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
    }
}

fn set_screen_fullscreen(screen: &mut Screen, monitor: Option<winit::monitor::MonitorHandle>) {
    screen
        .window
        .set_fullscreen(Some(Fullscreen::Borderless(monitor)));
    screen.fullscreen = true;
    screen.pending_windowed_size = None;
    screen.geometry_lock_until = Some(Instant::now() + Duration::from_millis(700));
}

fn choose_windowed_size(monitor: &winit::monitor::MonitorHandle, percent: u32) -> (u32, u32) {
    let size = monitor.size();
    (
        ((size.width as f64 * percent as f64 / 100.0).round() as u32)
            .clamp(320, size.width.max(320)),
        ((size.height as f64 * percent as f64 / 100.0).round() as u32)
            .clamp(240, size.height.max(240)),
    )
}

fn monitor_for_screen<'a>(
    monitors: &'a [winit::monitor::MonitorHandle],
    screen: &Screen,
) -> Option<&'a winit::monitor::MonitorHandle> {
    monitors
        .get(screen.monitor_index)
        .or_else(|| monitors.first())
}

/// Resize a windowed screen so its inner area matches the image aspect ratio.
/// The user's chosen dimensions act as a bounding box. No transparency or
/// hit-test trickery is involved: the window itself ends where the image ends.
/// Returns true when a resize request is in flight and rendering should wait
/// for the resulting `Resized` event instead of drawing twice.
fn fit_window_to_image(screen: &mut Screen, img_w: u32, img_h: u32) -> bool {
    if screen.fullscreen
        || screen.fit != FitMode::Letterbox
        || screen.empty_space != EmptySpaceMode::RevealBehind
    {
        return false;
    }
    let (max_w, max_h) = screen.windowed_size;
    let target = fit_within(img_w, img_h, max_w, max_h);
    let current = screen.window.inner_size();
    if current.width.abs_diff(target.0) <= 1 && current.height.abs_diff(target.1) <= 1 {
        return false;
    }

    let old_inner = screen.window.inner_size();
    let old_outer = screen.window.outer_size();
    let old_pos = screen.window.outer_position().ok();
    screen.pending_windowed_size = Some(target);
    screen.geometry_lock_until = Some(Instant::now() + Duration::from_millis(350));
    let applied = screen
        .window
        .request_inner_size(winit::dpi::PhysicalSize::new(target.0, target.1));

    // Keep the window centered where it was while it changes aspect ratio.
    if let Some(pos) = old_pos {
        let frame_w = old_outer.width as i32 - old_inner.width as i32;
        let frame_h = old_outer.height as i32 - old_inner.height as i32;
        let center_x = pos.x + old_outer.width as i32 / 2;
        let center_y = pos.y + old_outer.height as i32 / 2;
        let new_outer_w = target.0 as i32 + frame_w;
        let new_outer_h = target.1 as i32 + frame_h;
        screen
            .window
            .set_outer_position(winit::dpi::PhysicalPosition::new(
                center_x - new_outer_w / 2,
                center_y - new_outer_h / 2,
            ));
    }

    // `None` means the display server will deliver the real size in a later
    // Resized event. `Some` means the size was applied (or refused) now, so
    // rendering can continue without relying on another event.
    if applied.is_some() {
        screen.pending_windowed_size = None;
    }
    applied.is_none()
}

/// Render `path` into the surface buffer. Letterbox scales-to-fit
/// (upscaling allowed) with black borders; Fill scales-to-cover and
/// center-crops the overflow; SmartFill scales-to-cover but shifts the crop
/// window so detected faces (expanded to approximate whole people) stay
/// visible — falling back to centered crop when no faces are known.
fn render(screen: &mut Screen, path: &Path, info: Option<&ImgInfo>) {
    if !screen.fullscreen
        && screen.fit == FitMode::Letterbox
        && screen.empty_space == EmptySpaceMode::RevealBehind
    {
        if let Ok((img_w, img_h)) = image::image_dimensions(path) {
            if fit_window_to_image(screen, img_w, img_h) {
                return;
            }
        }
    }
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

    let ratio_w = sw as f64 / img.width() as f64;
    let ratio_h = sh as f64 / img.height() as f64;
    let aspect_delta = (ratio_w / ratio_h - 1.0).abs();
    let hugging_image = !screen.fullscreen
        && screen.fit == FitMode::Letterbox
        && screen.empty_space == EmptySpaceMode::RevealBehind
        && aspect_delta < 0.01;
    let scale = match screen.fit {
        FitMode::Letterbox if hugging_image => ratio_w.max(ratio_h),
        FitMode::Letterbox => ratio_w.min(ratio_h),
        FitMode::Fill | FitMode::SmartFill => ratio_w.max(ratio_h),
    };
    let tw = ((img.width() as f64 * scale).round() as u32).max(1);
    let th = ((img.height() as f64 * scale).round() as u32).max(1);

    // Center the image; in fill modes tw/th exceed the screen and the
    // offset goes negative (image shifted left/up relative to screen).
    let mut ox = (sw as i64 - tw as i64) / 2;
    let mut oy = (sh as i64 - th as i64) / 2;

    // Smart fill: shift the crop window so the people span stays visible.
    if screen.fit == FitMode::SmartFill {
        if let Some(ii) = info {
            if !ii.faces.is_empty() {
                // Face boxes are in original-image coordinates. Expand them
                // to approximate whole people (bodies extend below the
                // face), then scale into resized-image coordinates.
                let mut xlo = i64::MAX;
                let mut xhi = i64::MIN;
                let mut ylo = i64::MAX;
                let mut yhi = i64::MIN;
                for &[fx, fy, fw, fh] in &ii.faces {
                    let (fx, fy, fw, fh) = (fx as f64, fy as f64, fw as f64, fh as f64);
                    let x0 = (fx - 0.6 * fw).max(0.0);
                    let x1 = (fx + fw + 0.6 * fw).min(img.width() as f64);
                    let y0 = (fy - 0.8 * fh).max(0.0);
                    let y1 = (fy + fh + 2.2 * fh).min(img.height() as f64);
                    xlo = xlo.min((x0 * scale) as i64);
                    xhi = xhi.max((x1 * scale) as i64);
                    ylo = ylo.min((y0 * scale) as i64);
                    yhi = yhi.max((y1 * scale) as i64);
                }
                ox = smart_offset(sw as i64, tw as i64, xlo, xhi);
                oy = smart_offset(sh as i64, th as i64, ylo, yhi);
            }
        }
    }

    // Visible window in scaled-image coordinates. Screen position (ox+x)
    // must be in [0, sw) and x in [0, tw).
    let vx0 = (-ox).clamp(0, tw as i64);
    let vy0 = (-oy).clamp(0, th as i64);
    let vx1 = (sw as i64 - ox).clamp(0, tw as i64);
    let vy1 = (sh as i64 - oy).clamp(0, th as i64);
    let vw = (vx1 - vx0).max(0) as u32;
    let vh = (vy1 - vy0).max(0) as u32;
    if vw == 0 || vh == 0 {
        buf.present().ok();
        return;
    }

    // Crop BEFORE resizing: map the visible window back into original-image
    // coordinates (expanding outward to whole pixels) and let the resizer
    // crop + scale in a single pass. Pixels that would be cropped away are
    // never resampled — much faster in fill modes — and the resampling
    // itself is Lanczos3 with SIMD instead of bilinear-triangle.
    let img = img.to_rgb8();
    let (iw, ih) = (img.width() as f64, img.height() as f64);
    let crop_l = (vx0 as f64 / scale).floor().max(0.0).min(iw - 1.0);
    let crop_t = (vy0 as f64 / scale).floor().max(0.0).min(ih - 1.0);
    let crop_r = (vx1 as f64 / scale).ceil().min(iw).max(crop_l + 1.0);
    let crop_b = (vy1 as f64 / scale).ceil().min(ih).max(crop_t + 1.0);

    let Some(pixels) = resize_crop(
        &img,
        (crop_l, crop_t, crop_r - crop_l, crop_b - crop_t),
        vw,
        vh,
    ) else {
        buf.present().ok();
        return;
    };

    // Blit: source pixel (x, y) of the resized crop lands at screen position
    // (ox + vx0 + x, oy + vy0 + y); all coordinates non-negative here.
    let bx = (ox + vx0) as usize;
    let by = (oy + vy0) as usize;
    let (vwu, vhu) = (vw as usize, vh as usize);
    for y in 0..vhu {
        let row = (by + y) * sw + bx;
        for x in 0..vwu {
            let p = (y * vwu + x) * 3;
            buf[row + x] =
                ((pixels[p] as u32) << 16) | ((pixels[p + 1] as u32) << 8) | pixels[p + 2] as u32;
        }
    }
    buf.present().ok();
}

impl App {
    fn in_use(&self) -> HashSet<PathBuf> {
        self.screens
            .iter()
            .filter_map(|s| s.current.clone())
            .collect()
    }

    fn advance(&mut self, idx: usize) {
        let in_use = self.in_use();
        let group = self.screens[idx].group;
        let size = self.screens[idx].window.inner_size();
        let aspect = size.width as f64 / (size.height.max(1)) as f64;
        let aspect_match = !self.cli.no_aspect_match;
        if let Some(next) =
            self.groups[group].next(&in_use, &self.prefs, aspect, &self.info, aspect_match)
        {
            let ii = self.info.get(&next).cloned();
            render(&mut self.screens[idx], &next, ii.as_ref());
            self.screens[idx].current = Some(next);
        }
    }

    /// Re-render the current image of a screen (resize / fit-mode change).
    fn rerender(&mut self, idx: usize) {
        if let Some(current) = self.screens[idx].current.clone() {
            let ii = self.info.get(&current).cloned();
            render(&mut self.screens[idx], &current, ii.as_ref());
        }
    }

    fn rescan(&mut self) {
        let folders_per_group = self.folders_per_group.clone();
        let extras = self.extra_images_per_group.clone();
        for (gi, folders) in folders_per_group.iter().enumerate() {
            let mut images = Vec::new();
            for folder in folders {
                images.extend(collect_images(folder, self.cli.recursive));
            }
            images.extend(
                extras
                    .get(gi)
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter(|p| p.exists())
                    .cloned(),
            );
            images.sort();
            images.dedup();
            if !images.is_empty() {
                self.scan_tx.send(images.clone()).ok();
                self.groups[gi] = Deck::new(images, !self.cli.no_shuffle);
                eprintln!(
                    "screenshow: rescanned group {gi}: {} images",
                    self.groups[gi].images.len()
                );
            } else {
                self.groups[gi] = Deck::new(images, !self.cli.no_shuffle);
                eprintln!("screenshow: group {gi} has no images");
            }
        }
    }

    /// Add folders to a group's pool (persisted) and rescan.
    fn source_add_folders(&mut self, group: usize, paths: Vec<PathBuf>) {
        let name = self.group_names[group].clone();
        for p in &paths {
            if !self.folders_per_group[group].contains(p) {
                self.folders_per_group[group].push(p.clone());
            }
            self.prefs.add_folder(&name, p);
        }
        eprintln!(
            "screenshow: added {} folder(s) to group {name:?}",
            paths.len()
        );
        self.rescan();
    }

    /// Remove one folder from a group's pool (persisted) and rescan.
    fn source_remove_folder(&mut self, group: usize, folder: &Path) {
        let name = self.group_names[group].clone();
        // Was this folder itself menu-added? Then removal cancels the addition.
        let was_added = self
            .prefs
            .sources
            .get(&name)
            .map(|d| {
                d.added_folders
                    .contains(&folder.to_string_lossy().into_owned())
            })
            .unwrap_or(false);
        self.folders_per_group[group].retain(|f| f != folder);
        self.prefs.remove_folder(&name, folder, was_added);
        eprintln!(
            "screenshow: removed folder {} from group {name:?}",
            folder.display()
        );
        self.rescan();
    }

    /// Add individual image files to a group (persisted) and rescan.
    fn source_add_images(&mut self, group: usize, paths: Vec<PathBuf>) {
        let name = self.group_names[group].clone();
        for p in &paths {
            if !self.extra_images_per_group[group].contains(p) {
                self.extra_images_per_group[group].push(p.clone());
            }
        }
        self.prefs.add_images(&name, &paths);
        eprintln!(
            "screenshow: added {} picture(s) to group {name:?}",
            paths.len()
        );
        self.rescan();
    }

    /// Remove an individually-added picture (persisted) and rescan.
    fn source_remove_added_image(&mut self, group: usize, path: &Path) {
        let name = self.group_names[group].clone();
        self.extra_images_per_group[group].retain(|p| p != path);
        self.prefs.remove_added_image(&name, path);
        eprintln!(
            "screenshow: removed picture {} from group {name:?}",
            path.display()
        );
        self.rescan();
    }
}

// ---------------------------------------------------------------------------
// Context menu
// ---------------------------------------------------------------------------

fn shorten_path(path: &Path) -> String {
    // Last two components are usually enough to recognize a folder.
    let mut parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.len() > 2 {
        parts = parts.split_off(parts.len() - 2);
        format!("…/{}", parts.join("/"))
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn build_menu(
    screen: &Screen,
    folders: &[PathBuf],
    added_images: &[PathBuf],
) -> muda::Menu {
    let paused = screen.paused;
    let fit = screen.fit;
    let fullscreen = screen.fullscreen;
    let power_recovery = screen.power_recovery;
    let power_z_order = screen.power_z_order;
    let empty_space = screen.empty_space;
    let menu = muda::Menu::new();
    let item = |id: &str, text: &str| MenuItem::with_id(id, text, true, None);

    menu.append(&item("next", "Next image")).ok();
    menu.append(&item(
        "pause",
        if paused {
            "Resume this screen"
        } else {
            "Pause this screen"
        },
    ))
    .ok();
    menu.append(&PredefinedMenuItem::separator()).ok();

    let speed = Submenu::new("Speed", true);
    for (id, text) in [
        ("speed_half", "2× faster"),
        ("speed_double", "2× slower"),
        ("speed_reset", "Reset to startup interval"),
    ] {
        speed.append(&item(id, text)).ok();
    }
    speed.append(&PredefinedMenuItem::separator()).ok();
    for (id, text) in [
        ("speed_s2", "Every 2 seconds"),
        ("speed_s5", "Every 5 seconds"),
        ("speed_s10", "Every 10 seconds"),
        ("speed_s30", "Every 30 seconds"),
        ("speed_s60", "Every minute"),
        ("speed_s300", "Every 5 minutes"),
    ] {
        speed.append(&item(id, text)).ok();
    }
    menu.append(&speed).ok();

    let freq = Submenu::new("Frequency of this image", true);
    freq.append(&item("freq_up", "Show more often (×2)")).ok();
    freq.append(&item("freq_down", "Show less often (÷2)")).ok();
    freq.append(&item("freq_reset", "Reset frequency")).ok();
    freq.append(&PredefinedMenuItem::separator()).ok();
    freq.append(&item("freq_exclude", "Never show again (remembered)"))
        .ok();
    menu.append(&freq).ok();

    let fitmenu = Submenu::new("Fit mode", true);
    let check = |m: FitMode| if fit == m { " ✓" } else { "" };
    fitmenu
        .append(&item(
            "fit_letterbox",
            &format!("Fit with black borders{}", check(FitMode::Letterbox)),
        ))
        .ok();
    fitmenu
        .append(&item(
            "fit_fill",
            &format!("Fill screen (crop){}", check(FitMode::Fill)),
        ))
        .ok();
    fitmenu
        .append(&item(
            "fit_smart",
            &format!("Fill, keep people in frame{}", check(FitMode::SmartFill)),
        ))
        .ok();
    menu.append(&fitmenu).ok();

    let windowmenu = Submenu::new("Window size", true);
    windowmenu
        .append(&item(
            "window_fullscreen",
            if fullscreen {
                "Fullscreen ✓"
            } else {
                "Fullscreen"
            },
        ))
        .ok();
    for pct in [90, 75, 50, 33] {
        windowmenu
            .append(&item(
                &format!("window_p{pct}"),
                &format!("Windowed — {pct}% of screen"),
            ))
            .ok();
    }
    menu.append(&windowmenu).ok();

    let powermenu = Submenu::new("After display power-save", true);
    let power_check = |m: PowerRecovery| if power_recovery == m { " ✓" } else { "" };
    powermenu
        .append(&item(
            "power_fullscreen",
            &format!(
                "Return to fullscreen{}",
                power_check(PowerRecovery::RestoreFullscreen)
            ),
        ))
        .ok();
    powermenu
        .append(&item(
            "power_keep",
            &format!(
                "Keep window size and position{}",
                power_check(PowerRecovery::KeepLayout)
            ),
        ))
        .ok();
    powermenu.append(&PredefinedMenuItem::separator()).ok();
    let z_order_check = |m: PowerZOrder| if power_z_order == m { " ✓" } else { "" };
    powermenu
        .append(&item(
            "power_z_maintain",
            &format!("Maintain z-order{}", z_order_check(PowerZOrder::Maintain)),
        ))
        .ok();
    powermenu
        .append(&item(
            "power_z_top",
            &format!(
                "Always reset by coming on top{}",
                z_order_check(PowerZOrder::RaiseOnTop)
            ),
        ))
        .ok();
    menu.append(&powermenu).ok();

    let backdrop = Submenu::new("Empty space", true);
    let backdrop_check = |m: EmptySpaceMode| if empty_space == m { " ✓" } else { "" };
    backdrop
        .append(&item(
            "empty_black",
            &format!("Black bars{}", backdrop_check(EmptySpaceMode::BlackBars)),
        ))
        .ok();
    backdrop
        .append(&item(
            "empty_reveal",
            &format!(
                "No bars — shrink window to image{}",
                backdrop_check(EmptySpaceMode::RevealBehind)
            ),
        ))
        .ok();
    menu.append(&backdrop).ok();

    let sources = Submenu::new("Sources", true);
    sources.append(&item("src_add_folder", "Add folder…")).ok();
    sources
        .append(&item("src_add_images", "Add individual pictures…"))
        .ok();
    if !folders.is_empty() || !added_images.is_empty() {
        sources.append(&PredefinedMenuItem::separator()).ok();
    }
    for (i, f) in folders.iter().enumerate() {
        sources
            .append(&item(
                &format!("rmfolder_{i}"),
                &format!("Remove folder: {}", shorten_path(f)),
            ))
            .ok();
    }
    for (i, p) in added_images.iter().enumerate() {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        sources
            .append(&item(
                &format!("rmimage_{i}"),
                &format!("Remove picture: {name}"),
            ))
            .ok();
    }
    menu.append(&sources).ok();

    menu.append(&PredefinedMenuItem::separator()).ok();
    menu.append(&item("reveal", "Reveal in file manager")).ok();
    menu.append(&item("copy_path", "Copy image path")).ok();
    menu.append(&item("rescan", "Rescan folders for new images"))
        .ok();
    menu.append(&PredefinedMenuItem::separator()).ok();
    menu.append(&item("minimize", "Minimize this screen")).ok();
    menu.append(&item("close_screen", "Close this screen")).ok();
    menu.append(&item("quit", "Quit screenshow")).ok();
    menu
}

/// Show a context menu on the window at logical position (x, y), using the
/// platform-specific muda entry point. Returns without effect on platforms
/// without support (currently Linux/*BSD).
fn popup_menu(menu: &muda::Menu, window: &Window, x: f64, y: f64) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let pos = dpi::Position::Logical(dpi::LogicalPosition::new(x, y));
    let raw = window.window_handle().map(|h| h.as_raw());
    #[cfg(target_os = "windows")]
    if let Ok(RawWindowHandle::Win32(h)) = raw {
        unsafe {
            menu.show_context_menu_for_hwnd(h.hwnd.get(), Some(pos));
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if let Ok(RawWindowHandle::AppKit(h)) = raw {
        unsafe {
            menu.show_context_menu_for_nsview(
                h.ns_view.as_ptr() as *const std::ffi::c_void,
                Some(pos),
            );
        }
        return;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    eprintln!("screenshow: context menus not yet supported on this platform");
    let _ = (pos, raw);
}

fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.to_string_lossy()))
            .spawn()
            .ok();
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .ok();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            std::process::Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .ok();
        }
    }
}

fn copy_to_clipboard(text: &str) {
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())) {
        Ok(()) => eprintln!("screenshow: copied to clipboard: {text}"),
        Err(e) => eprintln!("screenshow: clipboard error: {e}"),
    }
}

/// Signature of the current monitor set: names + positions + sizes, so any
/// power-cycle, reconnect, or rearrangement is detectable.
fn monitor_signature(monitors: &[winit::monitor::MonitorHandle]) -> Vec<String> {
    monitors
        .iter()
        .map(|m| {
            let pos = m.position();
            let size = m.size();
            format!(
                "{}:{}x{}@{},{}",
                m.name().unwrap_or_default(),
                size.width,
                size.height,
                pos.x,
                pos.y
            )
        })
        .collect()
}

/// Re-assert borderless fullscreen for every screen after the monitor
/// set changes (power-cycle, reconnect), restore minimized screens, create
/// windows for monitors that have no screen, and re-render everything.
fn recover_screens(
    app: &mut App,
    event_loop: &ActiveEventLoop,
    monitors: &[winit::monitor::MonitorHandle],
) {
    eprintln!(
        "screenshow: monitor set changed — restoring {} screen(s)",
        app.screens.len()
    );
    for idx in 0..app.screens.len() {
        let s = &mut app.screens[idx];
        let target = monitors
            .get(s.monitor_index)
            .cloned()
            .or_else(|| monitors.first().cloned());
        if s.power_recovery == PowerRecovery::RestoreFullscreen || s.fullscreen {
            set_screen_fullscreen(s, target);
        } else {
            let position = s.stable_windowed_position.or_else(|| {
                target
                    .as_ref()
                    .map(|m| centered_window_position(m, s.stable_windowed_size))
            });
            let size = s.stable_windowed_size;
            s.windowed_size = size;
            s.windowed_position = position;
            apply_windowed_geometry(s, size, position);
        }
        if s.minimized_by_user {
            // A power-cycle restore is explicit enough to undo a minimize.
            s.window.set_minimized(false);
            s.minimized_by_user = false;
        }
        if s.power_z_order == PowerZOrder::RaiseOnTop {
            raise_window_once(&s.window);
        }
        if let Some(current) = s.current.clone() {
            let ii = app.info.get(&current).cloned();
            render(s, &current, ii.as_ref());
        }
    }

    // Newly connected monitors beyond the existing screens get their own window.
    if monitors.len() > app.screens.len() && !app.groups.is_empty() {
        let context = match SoftContext::new(event_loop.owned_display_handle()) {
            Ok(c) => c,
            Err(_) => return,
        };
        let n_groups = app.groups.len();
        for (i, monitor) in monitors.iter().enumerate().skip(app.screens.len()) {
            let attrs = Window::default_attributes()
                .with_title(format!(
                    "screenshow — {}",
                    monitor.name().unwrap_or_else(|| format!("monitor {i}"))
                ))
                .with_fullscreen(Some(Fullscreen::Borderless(Some(monitor.clone()))));
            if let Ok(window) = event_loop.create_window(attrs) {
                let window = Rc::new(window);
                if let Ok(surface) = Surface::new(&context, window.clone()) {
                    eprintln!("screenshow: created window for reconnected monitor {i}");
                    app.screens.push(Screen {
                        window,
                        surface,
                        group: i % n_groups,
                        current: None,
                        next_switch: Instant::now(),
                        interval: app.cli.interval,
                        paused: false,
                        fit: FitMode::Letterbox,
                        cursor: (0.0, 0.0),
                        monitor_index: i,
                        minimized_by_user: false,
                        fullscreen: true,
                        windowed_size: default_windowed_size(monitor),
                        windowed_position: None,
                        stable_windowed_size: default_windowed_size(monitor),
                        stable_windowed_position: None,
                        power_recovery: PowerRecovery::RestoreFullscreen,
                        power_z_order: PowerZOrder::Maintain,
                        empty_space: EmptySpaceMode::BlackBars,
                        pending_windowed_size: None,
                        geometry_lock_until: None,
                    });
                }
            }
        }
    }
}

/// Raise the window to the top of the z-order exactly once, WITHOUT making
/// it always-on-top and WITHOUT stealing keyboard focus. Other windows can
/// still be raised above the slideshow afterwards. This runs only when the
/// user chooses the come-on-top monitor recovery behavior.
#[cfg(target_os = "windows")]
fn raise_window_once(window: &Window) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) {
        unsafe {
            SetWindowPos(
                h.hwnd.get() as HWND,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(target_os = "macos")]
fn raise_window_once(window: &Window) {
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if let Ok(RawWindowHandle::AppKit(h)) = window.window_handle().map(|h| h.as_raw()) {
        let view = h.ns_view.as_ptr() as *mut NSView;
        // The raw handle is borrowed, so retain it before asking AppKit for
        // its owning window. `orderFrontRegardless` raises within the normal
        // window level without making the window key or activating the app.
        if let Some(view) = unsafe { Retained::retain(view) } {
            if let Some(window) = view.window() {
                window.orderFrontRegardless();
            }
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn raise_window_once(_window: &Window) {}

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
        Cli {
            folders: picked,
            ..cli
        }
    } else {
        cli
    };

    // Build image groups: either named groups or a single shared pool.
    let mut group_defs: Vec<(String, Vec<PathBuf>)> = Vec::new();
    if !cli.groups.is_empty() {
        for spec in &cli.groups {
            let (name, paths) = spec.split_once('=').with_context(|| {
                format!("invalid --groups spec {spec:?} (expected NAME=PATH[,PATH...])")
            })?;
            let folders: Vec<PathBuf> = paths.split(',').map(PathBuf::from).collect();
            group_defs.push((name.to_string(), folders));
        }
    } else {
        group_defs.push(("default".to_string(), cli.folders.clone()));
    }

    let prefs = Prefs::load();

    // Apply persisted source adjustments (menu-added/removed folders and
    // individually added pictures) on top of the command-line folders.
    let mut decks = Vec::new();
    let mut group_names = Vec::new();
    let mut folders_per_group = Vec::new();
    let mut extra_images_per_group = Vec::new();
    for (name, cli_folders) in &group_defs {
        let folders = prefs.effective_folders(name, cli_folders);
        let extras: Vec<PathBuf> = prefs
            .effective_added_images(name)
            .into_iter()
            .filter(|p| p.exists())
            .collect();
        let mut images = Vec::new();
        for folder in &folders {
            images.extend(collect_images(folder, cli.recursive));
        }
        images.extend(extras.iter().cloned());
        images.sort();
        images.dedup();
        if images.is_empty() && folders != *cli_folders {
            // Persisted removals emptied the pool — fall back to the
            // command-line folders rather than refusing to start.
            eprintln!("screenshow: group {name:?}: saved source adjustments left no images; ignoring them");
            let mut images2 = Vec::new();
            for folder in cli_folders {
                images2.extend(collect_images(folder, cli.recursive));
            }
            images2.sort();
            images2.dedup();
            if !images2.is_empty() {
                group_names.push(name.clone());
                folders_per_group.push(cli_folders.clone());
                extra_images_per_group.push(Vec::new());
                decks.push(Deck::new(images2, !cli.no_shuffle));
                continue;
            }
        }
        if images.is_empty() {
            anyhow::bail!("group {name:?}: no images found in {folders:?}");
        }
        eprintln!("screenshow: group {name:?}: {} images", images.len());
        group_names.push(name.clone());
        folders_per_group.push(folders);
        extra_images_per_group.push(extras);
        decks.push(Deck::new(images, !cli.no_shuffle));
    }

    // Background scanner: probe dimensions + detect faces for every image.
    let (scan_tx, scan_rx) = mpsc::channel::<Vec<PathBuf>>();
    let (info_tx, info_rx) = mpsc::channel::<(PathBuf, ImgInfo)>();
    {
        let all: Vec<PathBuf> = decks.iter().flat_map(|d| d.images.clone()).collect();
        scan_tx.send(all).ok();
        std::thread::Builder::new()
            .name("screenshow-scan".into())
            .spawn(move || scan_worker(scan_rx, info_tx))
            .ok();
    }

    if !prefs.blacklisted.is_empty() {
        eprintln!(
            "screenshow: loaded prefs: {} weighted, {} blacklisted",
            prefs.weights.len(),
            prefs.blacklisted.len()
        );
    }

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut app = App {
        cli,
        group_names,
        folders_per_group,
        extra_images_per_group,
        groups: decks,
        screens: Vec::new(),
        prefs,
        menu_window: None,
        initialized: false,
        monitor_sig: Vec::new(),
        last_monitor_check: Instant::now(),
        info: HashMap::new(),
        info_rx,
        scan_tx,
        last_cache_save: Instant::now(),
        cache_dirty: false,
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

        let context =
            SoftContext::new(event_loop.owned_display_handle()).expect("softbuffer context");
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
                .with_title(format!(
                    "screenshow — {}",
                    monitor.name().unwrap_or_else(|| format!("monitor {i}"))
                ))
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
            let stagger =
                Duration::from_secs_f64(app.cli.interval * i as f64 / monitors.len().max(1) as f64);
            app.screens.push(Screen {
                window,
                surface,
                group: i % n_groups,
                current: None,
                next_switch: Instant::now() + stagger,
                interval: app.cli.interval,
                paused: false,
                fit: FitMode::Letterbox,
                cursor: (0.0, 0.0),
                monitor_index: i,
                minimized_by_user: false,
                fullscreen: true,
                windowed_size: default_windowed_size(monitor),
                windowed_position: None,
                stable_windowed_size: default_windowed_size(monitor),
                stable_windowed_position: None,
                power_recovery: PowerRecovery::RestoreFullscreen,
                power_z_order: PowerZOrder::Maintain,
                empty_space: EmptySpaceMode::BlackBars,
                pending_windowed_size: None,
                geometry_lock_until: None,
            });
        }
        app.monitor_sig = monitor_signature(&monitors);
        app.last_monitor_check = Instant::now();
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
                    Key::Named(NamedKey::Space) => {
                        // Space: next image on the focused screen.
                        if let Some(idx) = app.screens.iter().position(|s| s.window.id() == id) {
                            app.advance(idx);
                            let iv = app.screens[idx].interval;
                            app.screens[idx].next_switch =
                                Instant::now() + Duration::from_secs_f64(iv);
                        }
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("q") => {
                        app.screens.retain(|s| s.window.id() != id);
                        if app.screens.is_empty() {
                            event_loop.exit();
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(s) = app.screens.iter_mut().find(|s| s.window.id() == id) {
                    s.cursor = (position.x, position.y);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => {
                if state != ElementState::Pressed {
                    return;
                }
                let Some(idx) = app.screens.iter().position(|s| s.window.id() == id) else {
                    return;
                };
                app.menu_window = Some(id);
                let group = app.screens[idx].group;
                let menu = build_menu(
                    &app.screens[idx],
                    &app.folders_per_group[group],
                    &app.extra_images_per_group[group],
                );
                let (x, y) = app.screens[idx].cursor;
                popup_menu(&menu, app.screens[idx].window.as_ref(), x, y);
            }
            WindowEvent::Moved(position) => {
                if let Some(s) = app.screens.iter_mut().find(|s| s.window.id() == id) {
                    if !s.fullscreen {
                        s.windowed_position = Some((position.x, position.y));
                    }
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(idx) = app.screens.iter().position(|s| s.window.id() == id) {
                    let now = Instant::now();
                    let s = &mut app.screens[idx];
                    if !s.fullscreen {
                        let dimensions = (size.width, size.height);
                        if s.pending_windowed_size == Some(dimensions) {
                            s.pending_windowed_size = None;
                        } else if s
                            .geometry_lock_until
                            .map(|until| now >= until)
                            .unwrap_or(true)
                        {
                            // Manual resizes become the bounding box used by the
                            // aspect-hugging "no bars" mode.
                            s.windowed_size = dimensions;
                        }
                    }
                    app.rerender(idx);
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

        // Drain menu events.
        let events: Vec<String> = muda::MenuEvent::receiver()
            .try_iter()
            .map(|e| e.id.0.clone())
            .collect();
        for id in events {
            handle_menu_event(app, event_loop, &id);
        }

        let now = Instant::now();

        // Drain background scan results into the info cache.
        let mut drained = 0usize;
        while let Ok((path, ii)) = app.info_rx.try_recv() {
            app.info.insert(path, ii);
            drained += 1;
        }
        if drained > 0 {
            app.cache_dirty = true;
        }
        if app.cache_dirty && now.duration_since(app.last_cache_save) > Duration::from_secs(10) {
            save_info_cache(&app.info);
            app.last_cache_save = now;
            app.cache_dirty = false;
        }

        for idx in 0..app.screens.len() {
            if app.screens[idx].paused {
                continue;
            }
            if now >= app.screens[idx].next_switch {
                app.advance(idx);
                let iv = app.screens[idx].interval;
                app.screens[idx].next_switch = now + Duration::from_secs_f64(iv);
            }
        }

        // Poll the monitor set every 2s; restore screens after power-cycle/reconnect.
        if app.initialized && now.duration_since(app.last_monitor_check) > Duration::from_secs(2) {
            app.last_monitor_check = now;
            let monitors: Vec<_> = event_loop.available_monitors().collect();
            let sig = monitor_signature(&monitors);
            if sig != app.monitor_sig {
                if sig.is_empty() {
                    // All monitors off — nothing to do yet; signature change on
                    // power-on will trigger recovery.
                    app.monitor_sig = sig;
                } else {
                    app.monitor_sig = sig;
                    recover_screens(app, event_loop, &monitors);
                }
            } else {
                // While the monitor set is stable, checkpoint user-adjusted
                // geometry. Power-cycle recovery uses this rather than any
                // transient sizes the OS may have imposed while rearranging
                // windows onto a remaining display.
                for screen in &mut app.screens {
                    // Keep the bookkeeping honest when the user enters or
                    // leaves fullscreen through the native titlebar control
                    // rather than the context menu.
                    if screen
                        .geometry_lock_until
                        .map(|until| now >= until)
                        .unwrap_or(true)
                    {
                        screen.fullscreen = screen.window.fullscreen().is_some();
                    }
                    if !screen.fullscreen {
                        screen.stable_windowed_size = screen.windowed_size;
                        screen.stable_windowed_position = screen.windowed_position;
                    }
                }
            }
        }

        // Wake at the next due switch (or soon after, so menu events stay responsive).
        let next_due = app
            .screens
            .iter()
            .filter(|s| !s.paused)
            .map(|s| s.next_switch)
            .min()
            .unwrap_or_else(|| now + Duration::from_millis(500));
        let responsive_cap = now + Duration::from_millis(500);
        event_loop.set_control_flow(ControlFlow::WaitUntil(next_due.min(responsive_cap)));
    }
}

fn handle_menu_event(app: &mut App, event_loop: &ActiveEventLoop, id: &str) {
    let Some(win_id) = app.menu_window else {
        return;
    };
    let Some(idx) = app.screens.iter().position(|s| s.window.id() == win_id) else {
        return;
    };

    match id {
        "next" => {
            app.advance(idx);
            let iv = app.screens[idx].interval;
            app.screens[idx].next_switch = Instant::now() + Duration::from_secs_f64(iv);
        }
        "pause" => {
            let paused = !app.screens[idx].paused;
            app.screens[idx].paused = paused;
            if !paused {
                let iv = app.screens[idx].interval;
                app.screens[idx].next_switch = Instant::now() + Duration::from_secs_f64(iv);
            }
            eprintln!(
                "screenshow: screen {} {}",
                idx,
                if paused { "paused" } else { "resumed" }
            );
        }
        "speed_half" | "speed_double" | "speed_reset" => {
            let cur = app.screens[idx].interval;
            app.screens[idx].interval = match id {
                "speed_half" => (cur / 2.0).max(0.5),
                "speed_double" => (cur * 2.0).min(3600.0),
                _ => app.cli.interval,
            };
            let iv = app.screens[idx].interval;
            app.screens[idx].next_switch = Instant::now() + Duration::from_secs_f64(iv);
            eprintln!("screenshow: screen {idx} interval now {iv}s");
        }
        s if s.starts_with("speed_s") => {
            if let Ok(secs) = s.trim_start_matches("speed_s").parse::<f64>() {
                app.screens[idx].interval = secs;
                app.screens[idx].next_switch = Instant::now() + Duration::from_secs_f64(secs);
                eprintln!("screenshow: screen {idx} interval now {secs}s");
            }
        }
        "freq_up" | "freq_down" | "freq_reset" | "freq_exclude" => {
            let Some(current) = app.screens[idx].current.clone() else {
                return;
            };
            match id {
                "freq_up" => {
                    app.prefs.adjust_weight(&current, 2.0);
                    eprintln!(
                        "screenshow: {} weight now ×{}",
                        current.display(),
                        app.prefs.weight(&current)
                    );
                }
                "freq_down" => {
                    app.prefs.adjust_weight(&current, 0.5);
                    eprintln!(
                        "screenshow: {} weight now ×{}",
                        current.display(),
                        app.prefs.weight(&current)
                    );
                }
                "freq_reset" => {
                    app.prefs.reset_weight(&current);
                    eprintln!("screenshow: {} weight reset", current.display());
                }
                _ => {
                    app.prefs.blacklist(&current);
                    eprintln!("screenshow: blacklisted {}", current.display());
                    app.advance(idx);
                    let iv = app.screens[idx].interval;
                    app.screens[idx].next_switch = Instant::now() + Duration::from_secs_f64(iv);
                }
            }
        }
        "fit_letterbox" | "fit_fill" | "fit_smart" => {
            app.screens[idx].fit = match id {
                "fit_fill" => FitMode::Fill,
                "fit_smart" => FitMode::SmartFill,
                _ => FitMode::Letterbox,
            };
            app.rerender(idx);
        }
        "window_fullscreen" => {
            let monitors: Vec<_> = event_loop.available_monitors().collect();
            let target = monitor_for_screen(&monitors, &app.screens[idx]).cloned();
            set_screen_fullscreen(&mut app.screens[idx], target);
            app.rerender(idx);
        }
        s if s.starts_with("window_p") => {
            if let Ok(percent) = s.trim_start_matches("window_p").parse::<u32>() {
                let monitors: Vec<_> = event_loop.available_monitors().collect();
                if let Some(monitor) = monitor_for_screen(&monitors, &app.screens[idx]).cloned() {
                    let size = choose_windowed_size(&monitor, percent);
                    let position = centered_window_position(&monitor, size);
                    {
                        let screen = &mut app.screens[idx];
                        screen.windowed_size = size;
                        screen.windowed_position = Some(position);
                        screen.stable_windowed_size = size;
                        screen.stable_windowed_position = Some(position);
                        apply_windowed_geometry(screen, size, Some(position));
                    }
                    app.rerender(idx);
                    eprintln!("screenshow: screen {idx} windowed at {}×{}", size.0, size.1);
                }
            }
        }
        "power_fullscreen" | "power_keep" => {
            app.screens[idx].power_recovery = if id == "power_keep" {
                PowerRecovery::KeepLayout
            } else {
                PowerRecovery::RestoreFullscreen
            };
        }
        "power_z_maintain" | "power_z_top" => {
            app.screens[idx].power_z_order = if id == "power_z_top" {
                PowerZOrder::RaiseOnTop
            } else {
                PowerZOrder::Maintain
            };
        }
        "empty_black" | "empty_reveal" => {
            let mode = if id == "empty_reveal" {
                EmptySpaceMode::RevealBehind
            } else {
                EmptySpaceMode::BlackBars
            };
            let windowed_geometry =
                if mode == EmptySpaceMode::RevealBehind && app.screens[idx].fullscreen {
                    let monitors: Vec<_> = event_loop.available_monitors().collect();
                    monitor_for_screen(&monitors, &app.screens[idx])
                        .cloned()
                        .map(|monitor| {
                            let size = app.screens[idx].windowed_size;
                            let position = app.screens[idx]
                                .windowed_position
                                .unwrap_or_else(|| centered_window_position(&monitor, size));
                            (size, position)
                        })
                } else {
                    None
                };
            {
                let screen = &mut app.screens[idx];
                screen.empty_space = mode;
                if let Some((size, position)) = windowed_geometry {
                    // Revealing the desktop only makes sense once the screen is
                    // windowed, so make that transition instead of leaving the
                    // option apparently ineffective in fullscreen.
                    screen.stable_windowed_size = size;
                    screen.stable_windowed_position = Some(position);
                    apply_windowed_geometry(screen, size, Some(position));
                } else if mode == EmptySpaceMode::BlackBars && !screen.fullscreen {
                    // Restore the user's bounding box after the window had been
                    // shrunk around one image.
                    let size = screen.windowed_size;
                    let position = screen.windowed_position;
                    apply_windowed_geometry(screen, size, position);
                }
            }
            app.rerender(idx);
        }
        "src_add_folder" => {
            let group = app.screens[idx].group;
            if let Some(paths) = rfd::FileDialog::new()
                .set_title("screenshow — add folders to this screen's pool")
                .pick_folders()
            {
                if !paths.is_empty() {
                    app.source_add_folders(group, paths);
                }
            }
        }
        "src_add_images" => {
            let group = app.screens[idx].group;
            if let Some(paths) = rfd::FileDialog::new()
                .set_title("screenshow — add individual pictures")
                .add_filter("images", IMAGE_EXTS)
                .pick_files()
            {
                if !paths.is_empty() {
                    app.source_add_images(group, paths);
                }
            }
        }
        s if s.starts_with("rmfolder_") => {
            if let Ok(i) = s.trim_start_matches("rmfolder_").parse::<usize>() {
                let group = app.screens[idx].group;
                if let Some(folder) = app.folders_per_group[group].get(i).cloned() {
                    app.source_remove_folder(group, &folder);
                }
            }
        }
        s if s.starts_with("rmimage_") => {
            if let Ok(i) = s.trim_start_matches("rmimage_").parse::<usize>() {
                let group = app.screens[idx].group;
                if let Some(p) = app.extra_images_per_group[group].get(i).cloned() {
                    app.source_remove_added_image(group, &p);
                }
            }
        }
        "reveal" => {
            if let Some(current) = &app.screens[idx].current {
                reveal_in_file_manager(current);
            }
        }
        "copy_path" => {
            if let Some(current) = &app.screens[idx].current {
                copy_to_clipboard(&current.to_string_lossy());
            }
        }
        "rescan" => {
            app.rescan();
        }
        "minimize" => {
            app.screens[idx].window.set_minimized(true);
            app.screens[idx].minimized_by_user = true;
        }
        "close_screen" => {
            app.screens.remove(idx);
            app.menu_window = None;
            if app.screens.is_empty() {
                event_loop.exit();
            }
        }
        "quit" => {
            event_loop.exit();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_detector() -> Box<dyn rustface::Detector> {
        static MODEL_BYTES: &[u8] = include_bytes!("../model/seeta_fd_frontal_v1.0.bin");
        let mut d =
            rustface::create_detector_with_model(rustface::read_model(MODEL_BYTES).unwrap());
        d.set_score_thresh(2.0);
        d.set_min_face_size(24);
        d
    }

    #[test]
    fn detects_faces_in_group_photo() {
        let img = image::open("/tmp/scientists.jpg").unwrap();
        let faces = detect_faces(&img, test_detector().as_ref());
        assert!(faces.len() >= 10, "expected many faces, got {faces:?}");
    }

    #[test]
    fn fit_within_preserves_aspect_inside_bounds() {
        assert_eq!(fit_within(16, 9, 1920, 1080), (1920, 1080));

        let portrait = fit_within(9, 16, 1920, 1080);
        assert!(portrait.0 <= 1920 && portrait.1 <= 1080);
        assert_eq!(portrait, (608, 1080));

        // Upscaling is allowed, as in normal letterbox rendering.
        assert_eq!(fit_within(100, 100, 800, 400), (400, 400));
    }

    #[test]
    fn resize_crop_produces_correct_size_and_content() {
        let img = image::open("/tmp/scientists.jpg").unwrap().to_rgb8();
        // Crop a 500x500 region at (100, 100), upscale to 1000x1000.
        let out = resize_crop(&img, (100.0, 100.0, 500.0, 500.0), 1000, 1000).unwrap();
        assert_eq!(out.len(), 1000 * 1000 * 3);
        // Downscale the full image to thumbnail size.
        let out = resize_crop(
            &img,
            (0.0, 0.0, img.width() as f64, img.height() as f64),
            64,
            43,
        )
        .unwrap();
        assert_eq!(out.len(), 64 * 43 * 3);
    }

    #[test]
    fn smart_offset_keeps_people_visible() {
        // Screen 100 wide, scaled image 200 wide, people span x in [20, 80].
        // Feasible window (span 60 <= 100): expect offset in [-80, 20]∩[-100,0]
        // picked closest to centered (-50).
        let off = smart_offset(100, 200, 20, 80);
        let vis_lo = -off;
        let vis_hi = -off + 100;
        assert!(vis_lo <= 20 && vis_hi >= 80, "off={off}");
        assert_eq!(off, -20); // centered (-50) would cut x in [20,50); shift just enough

        // People at right edge [150, 190]: must shift crop rightward.
        let off = smart_offset(100, 200, 150, 190);
        let vis_lo = -off;
        let vis_hi = -off + 100;
        assert!(vis_lo <= 150 && vis_hi >= 190, "off={off}");

        // Span wider than screen [10, 190]: centers on people (center 100).
        let off = smart_offset(100, 200, 10, 190);
        assert_eq!(off, 50 - 100);
    }
}
