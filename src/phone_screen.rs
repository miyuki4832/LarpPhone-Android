//! In-world 3D phone screen blitter & shared state for the custom Bing phone app.
//!
//! When the custom Bing app is open on the in-game phone, WebView2 captures
//! frames of `m.youtube.com` on a background thread and submits them here via
//! [`submit_frame`]. Whenever the game finishes rendering into the 3D phone's
//! render target (on `OMSetRenderTargets` switch, command-list `Close`,
//! resource barrier, or `draw::readable`), [`maybe_blit`] / [`maybe_blit_after_rt`]
//! copies the latest frame (plus virtual cursor) straight into that guest render
//! target via `CopyTextureRegion` — preserving all pipeline state and working
//! even when the 3D phone mesh samples the texture via bindless descriptors.

#![allow(dead_code)] // (kept as ported: the pad's X / Y actions, the phone-open state)

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;


/// Whether the in-game phone UI app (`CELLPHONE`) is currently open.
static PHONE_OPEN: AtomicBool = AtomicBool::new(false);

/// Whether `poll_phone_open()` has ever observed the phone open in this session.
static PHONE_SEEN_OPEN: AtomicBool = AtomicBool::new(false);

pub(crate) const MUSIC_MARK: &[u8; 256*256*4] = include_bytes!("../icons/music.rgba");
pub(crate) const ANDROID_MARK: &[u8; 256*256*4] = include_bytes!("../icons/android.rgba");
pub(crate) const NHK_MARK: &[u8; 256*256*4] = include_bytes!("../icons/nhk.rgba");

/// Which custom web app is currently active on the 3D phone screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PhoneApp {
    None = 0,
    Bing = 1,
    Music = 2,
    Nhk = 3,
    Android = 4,
}

impl PhoneApp {
    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Bing,
            2 => Self::Music,
            3 => Self::Nhk,
            4 => Self::Android,
            _ => Self::None,
        }
    }
}

/// Active custom web app on the 3D phone screen (`PhoneApp as u8`).
static ACTIVE_APP: AtomicU8 = AtomicU8::new(PhoneApp::None as u8);

/// Whether Bing was toggled open manually via `F7` (so polling doesn't
/// immediately force-close it if the game's UIApp manager layout differs).
static OPENED_VIA_F7: AtomicBool = AtomicBool::new(false);

/// Whether the phone Bing feature has been enabled for this run.
static FEATURE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Generation counter incremented whenever a new WebView2 frame is submitted.
static FRAME_GEN: AtomicU64 = AtomicU64::new(0);

/// Virtual cursor position in normalized phone-screen coordinates (`0.0..=1.0`),
/// stored as `f32::to_bits()`.
static CURSOR_X: AtomicU32 = AtomicU32::new(0x3f00_0000); // 0.5
static CURSOR_Y: AtomicU32 = AtomicU32::new(0x3f00_0000); // 0.5
static CURSOR_VISIBLE: AtomicBool = AtomicBool::new(false);
/// Whether the cursor is over something the page can click (the hand).
static CURSOR_POINTER: AtomicBool = AtomicBool::new(false);

/// Whether the page is a Short (the arrows and the pad change Short).
static ON_SHORTS: AtomicBool = AtomicBool::new(false);

pub fn set_on_shorts(on: bool) {
    ON_SHORTS.store(on, Ordering::Relaxed);
}

pub fn on_shorts() -> bool {
    is_browser_open() && ON_SHORTS.load(Ordering::Relaxed)
}

pub fn set_cursor_pointer(on: bool) {
    CURSOR_POINTER.store(on, Ordering::Relaxed);
}

/// The arrow (hot spot: its tip, top left).
const ARROW: [&str; 14] = [
    "#",
    "##",
    "#.#",
    "#..#",
    "#...#",
    "#....#",
    "#.....#",
    "#......#",
    "#.......#",
    "#....#####",
    "#..#..#",
    "#.# #..#",
    "##  #..#",
    "     ##",
];

/// The hand over something to click: the middle finger up (hot spot: its tip).
const HAND: [&str; 15] = [
    "      ##",
    "     #..#",
    "     #..#",
    "     #..#",
    "     #..#",
    "   ###..###",
    "  #..#..#..##",
    "  #..#..#..#.#",
    "###..........#",
    "#..#.........#",
    " #...........#",
    "  #..........#",
    "   #........#",
    "    #.......#",
    "    #########",
];
const HAND_HOT_X: i32 = 6;

/// The cursor's pixel at (`dx`, `dy`) from the hot spot, if it covers it.
fn cursor_pixel(pointer: bool, dx: i32, dy: i32, scale: i32) -> Option<[u8; 4]> {
    let (rows, hot_x): (&[&str], i32) = if pointer { (&HAND, HAND_HOT_X) } else { (&ARROW, 0) };
    let col = (dx + hot_x * scale).div_euclid(scale);
    let row = dy.div_euclid(scale);
    if dy < 0 || col < 0 {
        return None;
    }
    match rows.get(row as usize)?.as_bytes().get(col as usize)? {
        b'#' => Some([0, 0, 0, 255]),
        b'.' => Some([255, 255, 255, 255]),
        _ => None,
    }
}

/// Latest matched 3D phone render target dimensions (packed `(w << 16) | h`)
/// for diagnostics / logging.
static MATCHED_RT_DIMS: AtomicU32 = AtomicU32::new(0);

/// Monotonic start instant for diagnostic timestamps and F7 debouncing.
static START_TIME: OnceLock<Instant> = OnceLock::new();
static LAST_F7_MS: AtomicU64 = AtomicU64::new(0);
/// Timestamp (`ms` since `START_TIME`) when the current custom phone app opened,
/// driving the brief animated splash + loading spinner (~850ms) on app launch.
static APP_OPENED_MS: AtomicU64 = AtomicU64::new(0);
const SPLASH_MIN_MS: u64 = 850;

/// Persistent diagnostic log file (`%TEMP%\victory-phone-yt.log`) so runtime
/// diagnostics are always inspectable even when launched from the GUI launcher.
static DIAG_FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn start_time() -> Instant {
    *START_TIME.get_or_init(Instant::now)
}

pub fn diag_log_path() -> PathBuf {
    crate::home().join("logs").join(format!("{}.log", crate::MOD_NAME))
}

/// Appends one timestamped diagnostic line to `%TEMP%\victory-phone-yt.log`.
pub fn diag_log(msg: &str) {
    let elapsed_ms = start_time().elapsed().as_millis();
    let lock = DIAG_FILE.get_or_init(|| {
        let path = diag_log_path();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .ok();
        Mutex::new(file)
    });
    if let Ok(mut guard) = lock.lock()
        && let Some(ref mut f) = *guard
    {
        let _ = writeln!(f, "[{elapsed_ms:>8}ms] {msg}");
        let _ = f.flush();
    }
}

/// Input events forwarded from the game window / gamepad to the WebView2 host.
#[derive(Clone, Debug)]
pub enum PhoneInput {
    MouseMove { nx: f32, ny: f32 },
    MouseButton { nx: f32, ny: f32, down: bool, right: bool },
    MouseWheel { delta_y: i32 },
    Key { vk: u16, down: bool },
    Char(char),
    PadClick(bool),
    PadScroll(i32),
    PadBack,
    HistoryBack,
    PadSearch,
    PadPlayPause,
    /// The next (1) or previous (-1) Short.
    Short(i32),
}

static INPUT_QUEUE: Mutex<Vec<PhoneInput>> = Mutex::new(Vec::new());

struct LatestFrame {
    width: u32,
    height: u32,
    /// Top-down BGRA8 pixels (`width * height * 4`).
    bgra: Vec<u8>,
    generation: u64,
}

static LATEST_FRAME: Mutex<LatestFrame> = Mutex::new(LatestFrame {
    width: 0,
    height: 0,
    bgra: Vec::new(),
    generation: 0,
});

/// Mark the phone Bing feature enabled (called when hooks install).
pub fn set_feature_enabled(enabled: bool) {
    FEATURE_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn feature_enabled() -> bool {
    FEATURE_ENABLED.load(Ordering::Relaxed)
}

pub fn set_phone_open(open: bool) {
    if open {
        PHONE_SEEN_OPEN.store(true, Ordering::Relaxed);
    }
    let was = PHONE_OPEN.swap(open, Ordering::Relaxed);
    if was != open {
        diag_log(&format!("phone_open changed: {was} -> {open}"));
    }
    if was && !open && PHONE_SEEN_OPEN.load(Ordering::Relaxed) && !OPENED_VIA_F7.load(Ordering::Relaxed) {
        // Putting the phone away automatically closes the Bing app.
        set_browser_open(false);
    }
}

pub fn is_phone_open() -> bool {
    PHONE_OPEN.load(Ordering::Relaxed)
}

pub fn active_app() -> PhoneApp {
    PhoneApp::from_u8(ACTIVE_APP.load(Ordering::Acquire))
}

pub fn open_app(app: PhoneApp) {
    if app == PhoneApp::None {
        OPENED_VIA_F7.store(false, Ordering::Relaxed);
    }
    let prev = PhoneApp::from_u8(ACTIVE_APP.swap(app as u8, Ordering::AcqRel));
    if prev != app {
        crate::controls::reset();
        crate::input::update_input_mode();
        let open = app != PhoneApp::None;
        tracing::info!(?prev, ?app, "phone-yt: custom phone app changed");
        diag_log(&format!(
            "phone_app changed: {prev:?} -> {app:?} (via_f7={})",
            OPENED_VIA_F7.load(Ordering::Relaxed)
        ));
        // Clear any stale frame from a different app so the newly opened app
        // immediately shows its own loading splash until WebView2 submits a frame.
        {
            let generation = FRAME_GEN.fetch_add(1, Ordering::Relaxed) + 1;
            let mut guard = LATEST_FRAME.lock().unwrap_or_else(|e| e.into_inner());
            guard.width = 0;
            guard.height = 0;
            guard.bgra.clear();
            guard.generation = generation;
        }
        if open {
            let now_ms = start_time().elapsed().as_millis() as u64;
            APP_OPENED_MS.store(now_ms, Ordering::Release);
            set_cursor_norm(0.5, 0.5, true);
        } else {
            CURSOR_VISIBLE.store(false, Ordering::Relaxed);
        }
    }
}

pub fn set_browser_open(open: bool) {
    open_app(if open { PhoneApp::Bing } else { PhoneApp::None });
}

/// Debounced F7 toggle callable from either `WM_KEYDOWN` or background polling
/// without double-toggling.
pub fn toggle_browser(source: &str) -> bool {
    let now_ms = start_time().elapsed().as_millis() as u64;
    let prev_ms = LAST_F7_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev_ms) < 300 {
        return false;
    }
    if LAST_F7_MS
        .compare_exchange(prev_ms, now_ms, Ordering::SeqCst, Ordering::Relaxed)
        .is_err()
    {
        return false;
    }
    let next = !is_browser_open();
    OPENED_VIA_F7.store(next, Ordering::Relaxed);
    diag_log(&format!("F7 pressed ({source}) -> next youtube_open={next}"));
    set_browser_open(next);
    true
}

pub fn is_browser_open() -> bool {
    active_app() != PhoneApp::None
}

/// True when Bing is open on the phone and the F1 menu is not covering it,
/// so keyboard/gamepad controls should drive Bing instead of game actions.
pub fn is_capturing_input() -> bool {
    is_browser_open()
}

pub fn set_cursor_norm(nx: f32, ny: f32, visible: bool) {
    let x = nx.clamp(0.0, 1.0);
    let y = ny.clamp(0.0, 1.0);
    CURSOR_X.store(x.to_bits(), Ordering::Relaxed);
    CURSOR_Y.store(y.to_bits(), Ordering::Relaxed);
    CURSOR_VISIBLE.store(visible, Ordering::Relaxed);
}

pub fn move_cursor_delta(dx: f32, dy: f32) -> (f32, f32) {
    let x = (f32::from_bits(CURSOR_X.load(Ordering::Relaxed)) + dx).clamp(0.0, 1.0);
    let y = (f32::from_bits(CURSOR_Y.load(Ordering::Relaxed)) + dy).clamp(0.0, 1.0);
    CURSOR_X.store(x.to_bits(), Ordering::Relaxed);
    CURSOR_Y.store(y.to_bits(), Ordering::Relaxed);
    CURSOR_VISIBLE.store(true, Ordering::Relaxed);
    (x, y)
}

pub fn cursor_norm() -> (f32, f32, bool) {
    (
        f32::from_bits(CURSOR_X.load(Ordering::Relaxed)),
        f32::from_bits(CURSOR_Y.load(Ordering::Relaxed)),
        CURSOR_VISIBLE.load(Ordering::Relaxed),
    )
}

/// Submit a captured top-down BGRA8 frame from WebView2.
pub fn submit_frame(width: u32, height: u32, bgra: &[u8]) {
    if width == 0 || height == 0 || bgra.len() < (width as usize) * (height as usize) * 4 {
        return;
    }
    let generation = FRAME_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let mut guard = LATEST_FRAME.lock().unwrap_or_else(|e| e.into_inner());
    guard.width = width;
    guard.height = height;
    guard.bgra.clear();
    guard.bgra.extend_from_slice(&bgra[..(width as usize) * (height as usize) * 4]);
    guard.generation = generation;
    if generation == 1 || generation == 30 {
        diag_log(&format!("Phone submitted frame #{generation} ({width}x{height})"));
    }
}

pub fn push_input(ev: PhoneInput) {
    if active_app() == PhoneApp::None { enqueue(ev); }
    else { crate::controls::route(ev, enqueue); }
}
fn enqueue(ev: PhoneInput) {
    let mut q = INPUT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(ev, PhoneInput::MouseMove { .. })
        && let Some(last @ PhoneInput::MouseMove { .. }) = q.last_mut()
    {
        *last = ev;
    } else if q.len() < 256 {
        q.push(ev);
    }
}

pub fn take_inputs() -> Vec<PhoneInput> {
    std::mem::take(&mut *INPUT_QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Optional explicit render target size override via `LARP_PHONE_RT=WxH`.
fn forced_rt_size() -> Option<(u32, u32)> {
    static OVERRIDE: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let val = std::env::var("LARP_PHONE_RT").ok()?;
        let (w, h) = val.trim().split_once('x').or_else(|| val.trim().split_once('X'))?;
        Some((w.parse().ok()?, h.parse().ok()?))
    })
}

/// Returns whether a 2D guest render target matches the 3D in-game phone screen.
fn matches_phone_rt(desc: &D3D12_RESOURCE_DESC) -> bool {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        return false;
    }
    let w = desc.Width as u32;
    let h = desc.Height;
    if let Some((fw, fh)) = forced_rt_size() {
        return w == fw && h == fh;
    }
    // Exact native MV_Phone resolution from phone_host.xml (864x1536), or any
    // portrait 9:16-ish render target (height > width, 200..=1400 wide).
    if w == 864 && h == 1536 {
        return true;
    }
    if h > w && (200..=1400).contains(&w) && (360..=2400).contains(&h) {
        let aspect = w as f32 / h as f32;
        return (0.40..=0.72).contains(&aspect);
    }
    false
}

/// Map typeless formats to concrete copy-compatible DXGI formats.
fn concrete_format(fmt: DXGI_FORMAT) -> Option<(DXGI_FORMAT, u32)> {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some((DXGI_FORMAT_R8G8B8A8_UNORM, 4)),
        DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some((DXGI_FORMAT_B8G8R8A8_UNORM, 4)),
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
            Some((DXGI_FORMAT_R10G10B10A2_UNORM, 4))
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            Some((DXGI_FORMAT_R16G16B16A16_FLOAT, 8))
        }
        _ => None,
    }
}

pub(crate) const UPLOAD_RING: usize = 6;

struct UploadSlot {
    resource: ID3D12Resource,
    mapped: *mut u8,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    row_pitch: u32,
}

// SAFETY: Upload buffers are only accessed under `BLITTER`'s Mutex.
unsafe impl Send for UploadSlot {}

struct Blitter {
    slots: [Option<UploadSlot>; UPLOAD_RING],
    next_slot: usize,
    last_uploaded_gen: u64,
    last_cursor_key: u64,
    last_slot_used: usize,
    blit_count: u64,
}

static BLITTER: Mutex<Blitter> = Mutex::new(Blitter {
    slots: [const { None }; UPLOAD_RING],
    next_slot: 0,
    last_uploaded_gen: u64::MAX,
    last_cursor_key: u64::MAX,
    last_slot_used: 0,
    blit_count: 0,
});

/// Unique render-target descriptors observed while Bing is open, logged once
/// each to `%TEMP%\victory-phone-yt.log` to guarantee exact RT identification.
static SEEN_RTS: Mutex<Vec<(u32, u32, i32, u16, u32, &'static str)>> = Mutex::new(Vec::new());

fn note_rt_seen(desc: &D3D12_RESOURCE_DESC, copy_flags: u32, matched: bool, tag: &'static str) {
    let key = (
        desc.Width as u32,
        desc.Height,
        desc.Format.0,
        desc.MipLevels,
        desc.SampleDesc.Count,
        tag,
    );
    let mut seen = SEEN_RTS.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 96 && !seen.contains(&key) {
        seen.push(key);
        diag_log(&format!(
            "RT seen [{tag}]: {}x{} fmt={} mips={} samples={} array={} flags={:#x} matched={matched}",
            desc.Width,
            desc.Height,
            desc.Format.0,
            desc.MipLevels,
            desc.SampleDesc.Count,
            desc.DepthOrArraySize,
            copy_flags,
        ));
    }
}

fn ensure_slot<'a>(
    device: &ID3D12Device,
    slot: &'a mut Option<UploadSlot>,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    bpp: u32,
) -> Option<&'a mut UploadSlot> {
    let row_pitch = (width * bpp).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let needs_alloc = match slot {
        Some(s) => s.width != width || s.height != height || s.format != format,
        None => true,
    };
    if needs_alloc {
        let total_bytes = (row_pitch as u64) * (height as u64);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid device, upload heap, buffer desc.
        let res = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
        };
        if let Err(e) = res {
            tracing::warn!(%e, width, height, "phone-yt: failed to allocate upload buffer");
            diag_log(&format!("upload alloc failed {width}x{height}: {e}"));
            return None;
        }
        let resource = resource?;
        let mut mapped = std::ptr::null_mut();
        let read_range = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: persistently mapping upload buffer for CPU writes.
        if let Err(e) = unsafe { resource.Map(0, Some(&read_range), Some(&mut mapped)) } {
            tracing::warn!(%e, "phone-yt: failed to map upload buffer");
            return None;
        }
        *slot = Some(UploadSlot {
            resource,
            mapped: mapped.cast::<u8>(),
            width,
            height,
            format,
            row_pitch,
        });
    }
    slot.as_mut()
}

/// Convert sRGB byte `0..=255` to linear IEEE-754 half-float (`u16`).
#[inline]
fn srgb_u8_to_f16(v: u8) -> u16 {
    let c = (v as f32) * (1.0 / 255.0);
    let lin = if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    };
    f32_to_f16(lin)
}

#[inline]
fn f32_to_f16(f: f32) -> u16 {
    let bits = f.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((exp as u16) << 10) | ((mant >> 13) as u16)
    }
}

#[inline]
fn lerp_rgb(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

#[inline]
fn rgb_to_bgra(c: (f32, f32, f32)) -> [u8; 4] {
    [
        (c.2.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (c.1.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (c.0.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        255,
    ]
}

/// Renders a polished dark splash screen + animated loading spinner for the
/// active phone web app during launch (~850ms) and while WebView2 initializes.
#[inline]
fn sample_splash_bgra(
    spin_rad: f32,
    dx: u32,
    dy: u32,
    dst_w: u32,
    dst_h: u32,
) -> [u8; 4] {
    let scale = (dst_w.min(dst_h) as f32) / 512.0;
    let fx = (dx as f32 - dst_w as f32 * 0.5) / scale;
    let fy_raw = (dy as f32 - dst_h as f32 * 0.5) / scale;
    // Place the app mark slightly above center and the animated spinner below it.
    let fy = fy_raw + 48.0;
    let dist = (fx * fx + fy * fy).sqrt();

    let glow = (1.0 - dist / 270.0).clamp(0.0, 1.0);
    let bg = lerp_rgb((0.033, 0.060, 0.086), (0.029, 0.22, 0.34), glow * glow);
    let lens = ((fx + 17.0).hypot(fy + 17.0) - 44.0).abs();
    let lens_mask = (8.0 - lens).clamp(0.0, 1.0);
    let shaft = ((fy - fx).abs() * 0.7071 - 2.0).abs();
    let handle_mask = if (30.0..=105.0).contains(&(fx + fy)) {
        (8.0 - shaft).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut base_col = lerp_rgb(bg, (0.92, 0.97, 1.0), lens_mask.max(handle_mask));

    if let Some(icon) = match active_app() {
        PhoneApp::Music => Some(MUSIC_MARK),
        PhoneApp::Nhk => Some(NHK_MARK),
        PhoneApp::Android => Some(ANDROID_MARK),
        _ => None,
    } {
        base_col = bg;
        let x = (128.0 + fx*1.45) as i32;
        let y = (128.0 + fy*1.45) as i32;
        if (0..256).contains(&x) && (0..256).contains(&y) {
            let i = ((y*256+x)*4) as usize;
            let ch = |n: usize| icon[i+n] as f32/255.0;
            base_col = lerp_rgb(bg,(ch(0),ch(1),ch(2)),ch(3));
        }
    }
    // Animated circular loading spinner centered cleanly below the logo.
    let sy = fy_raw - 140.0;
    let sdist = (fx * fx + sy * sy).sqrt();
    let ring_r = 28.0_f32;
    let ring_half_w = 4.2_f32;
    let ring_cov = (ring_half_w + 1.0 - (sdist - ring_r).abs()).clamp(0.0, 1.0);
    if ring_cov > 0.0 {
        // Subtle track ring.
        let track = (0.24, 0.24, 0.27);
        base_col = lerp_rgb(base_col, track, ring_cov * 0.65);

        // Rotating bright arc (~115 deg sweep) with smooth tail fade.
        let mut a = sy.atan2(fx) - spin_rad;
        a = a.rem_euclid(std::f32::consts::TAU);
        let sweep = 2.0_f32; // ~115 deg
        if a <= sweep {
            let tail = (a / sweep).powf(0.6);
            let accent = (0.42, 0.78, 1.0);
            base_col = lerp_rgb(base_col, accent, ring_cov * tail);
        }
    }

    rgb_to_bgra(base_col)
}

/// Sample either the live WebView2 BGRA buffer or the active app's loading
/// splash + spinner while launching or waiting for WebView2.
#[allow(clippy::too_many_arguments)]
#[inline]
fn sample_source_bgra(
    src: &LatestFrame,
    show_splash: bool,
    spin_rad: f32,
    dx: u32,
    dy: u32,
    dst_w: u32,
    dst_h: u32,
) -> [u8; 4] {
    if !show_splash && src.width > 0 && src.height > 0 && !src.bgra.is_empty() {
        let sx = ((dx as u64 * src.width as u64) / dst_w as u64).min(src.width as u64 - 1) as usize;
        let sy = ((dy as u64 * src.height as u64) / dst_h as u64).min(src.height as u64 - 1) as usize;
        let off = (sy * src.width as usize + sx) * 4;
        return [src.bgra[off], src.bgra[off + 1], src.bgra[off + 2], 255];
    }
    sample_splash_bgra(spin_rad, dx, dy, dst_w, dst_h)
}

/// Fill `slot.mapped` with the scaled/converted frame plus optional cursor dot.
fn fill_upload(
    slot: &mut UploadSlot,
    src: &LatestFrame,
    show_splash: bool,
    spin_rad: f32,
    cursor: (f32, f32, bool),
    dst_srgb: bool,
) {
    let w = slot.width;
    let h = slot.height;
    let pitch = slot.row_pitch as usize;
    let cx = (cursor.0 * w as f32) as i32;
    let cy = (cursor.1 * h as f32) as i32;
    let show_cursor = cursor.2 && !show_splash;
    let scale = ((w.min(h) as f32) / 300.0).round().max(2.0) as i32;
    let content_h = if show_splash { h } else { crate::controls::height(h) };
    let hover = crate::controls::hover(cursor);
    let pointer = hover.is_some() || CURSOR_POINTER.load(Ordering::Relaxed);
    let (top, bottom) = (cy, cy + 16 * scale);

    for y in 0..h {
        // SAFETY: row `y` is within the allocated upload buffer (`height * row_pitch`).
        let row = unsafe { std::slice::from_raw_parts_mut(slot.mapped.add(y as usize * pitch), pitch) };
        let dy_c = y as i32 - cy;
        let cursor_row = show_cursor && (top..bottom).contains(&(y as i32));

        for x in 0..w {
            let mut bgra = if y < content_h {
                sample_source_bgra(src, show_splash, spin_rad, x, y, w, content_h)
            } else {
                crate::controls::pixel(x, y - content_h, w, h - content_h, hover)
            };

            if cursor_row && let Some(px) = cursor_pixel(pointer, x as i32 - cx, dy_c, scale) {
                bgra = px;
            }

            let (b, g, r, a) = (bgra[0], bgra[1], bgra[2], bgra[3]);
            match slot.format {
                DXGI_FORMAT_R8G8B8A8_UNORM => {
                    let o = (x as usize) * 4;
                    row[o] = r;
                    row[o + 1] = g;
                    row[o + 2] = b;
                    row[o + 3] = a;
                }
                DXGI_FORMAT_B8G8R8A8_UNORM => {
                    let o = (x as usize) * 4;
                    row[o] = b;
                    row[o + 1] = g;
                    row[o + 2] = r;
                    row[o + 3] = a;
                }
                DXGI_FORMAT_R10G10B10A2_UNORM => {
                    let r10 = ((r as u32) * 1023 / 255) & 0x3ff;
                    let g10 = ((g as u32) * 1023 / 255) & 0x3ff;
                    let b10 = ((b as u32) * 1023 / 255) & 0x3ff;
                    let packed = r10 | (g10 << 10) | (b10 << 20) | (3u32 << 30);
                    let o = (x as usize) * 4;
                    row[o..o + 4].copy_from_slice(&packed.to_le_bytes());
                }
                DXGI_FORMAT_R16G16B16A16_FLOAT => {
                    let rh = if dst_srgb { f32_to_f16(r as f32 / 255.0) } else { srgb_u8_to_f16(r) };
                    let gh = if dst_srgb { f32_to_f16(g as f32 / 255.0) } else { srgb_u8_to_f16(g) };
                    let bh = if dst_srgb { f32_to_f16(b as f32 / 255.0) } else { srgb_u8_to_f16(b) };
                    let ah = 0x3c00u16; // 1.0f16
                    let o = (x as usize) * 8;
                    row[o..o + 2].copy_from_slice(&rh.to_le_bytes());
                    row[o + 2..o + 4].copy_from_slice(&gh.to_le_bytes());
                    row[o + 4..o + 6].copy_from_slice(&bh.to_le_bytes());
                    row[o + 6..o + 8].copy_from_slice(&ah.to_le_bytes());
                }
                _ => {}
            }
        }
    }
}

/// Whether a texture is the 3D phone screen's render target (a portrait colour
/// target of a format we can fill).
pub(crate) fn is_phone_target(desc: &D3D12_RESOURCE_DESC) -> bool {
    (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0) != 0
        && desc.MipLevels <= 1
        && matches_phone_rt(desc)
        && concrete_format(desc.Format).is_some()
}

/// The upload buffer holding the current web frame (plus cursor or splash)
/// for a target of `desc`, refilled when the frame or the cursor changed.
/// Returns the buffer and its footprint for `CopyTextureRegion`.
pub(crate) fn current_upload(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let (copy_fmt, bpp) = concrete_format(desc.Format)?;
    let rt_w = desc.Width as u32;
    let rt_h = desc.Height;
    let packed_dims = (rt_w << 16) | (rt_h & 0xffff);
    if MATCHED_RT_DIMS.swap(packed_dims, Ordering::Relaxed) != packed_dims {
        diag_log(&format!("LOCKED ONTO 3D phone screen RT: {rt_w}x{rt_h} fmt={}", desc.Format.0));
    }
    note_rt_seen(desc, desc.Flags.0 as u32, true, "barrier");

    let mut blitter = BLITTER.lock().unwrap_or_else(|e| e.into_inner());
    let cursor = cursor_norm();
    let now_ms = start_time().elapsed().as_millis() as u64;
    let elapsed_ms = now_ms.saturating_sub(APP_OPENED_MS.load(Ordering::Acquire));
    let app = active_app();
    let src_gen = FRAME_GEN.load(Ordering::Relaxed);
    let in_min_splash = elapsed_ms < SPLASH_MIN_MS;
    let anim_tick = if in_min_splash || src_gen == 0 { (now_ms / 33) << 1 } else { 0 };
    let cursor_key = (((cursor.0.to_bits() as u64) << 33) | ((cursor.1.to_bits() as u64) << 1) | (cursor.2 as u64))
        ^ anim_tick
        ^ ((app as u64) << 60)
        ^ ((CURSOR_POINTER.load(Ordering::Relaxed) as u64) << 62);
    let needs_upload = blitter.last_uploaded_gen != src_gen
        || blitter.last_cursor_key != cursor_key
        || blitter.slots[blitter.last_slot_used]
            .as_ref()
            .is_none_or(|s| s.width != rt_w || s.height != rt_h || s.format != copy_fmt);
    let slot_idx = if needs_upload {
        let idx = blitter.next_slot % UPLOAD_RING;
        blitter.next_slot = blitter.next_slot.wrapping_add(1);
        let slot = ensure_slot(device, &mut blitter.slots[idx], rt_w, rt_h, copy_fmt, bpp)?;
        let src = LATEST_FRAME.lock().unwrap_or_else(|e| e.into_inner());
        let show_splash = in_min_splash || src.width == 0 || src.height == 0 || src.bgra.is_empty();
        let spin_rad = (elapsed_ms as f32 * 0.0075).rem_euclid(std::f32::consts::TAU);
        let dst_srgb = matches!(desc.Format, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB);
        fill_upload(slot, &src, show_splash, spin_rad, cursor, dst_srgb);
        blitter.last_uploaded_gen = src.generation;
        blitter.last_cursor_key = cursor_key;
        blitter.last_slot_used = idx;
        idx
    } else {
        blitter.last_slot_used
    };
    blitter.blit_count += 1;
    if blitter.blit_count == 1 || blitter.blit_count == 60 {
        diag_log(&format!("blit #{} into {rt_w}x{rt_h} (src_gen={src_gen})", blitter.blit_count));
    }
    let slot = blitter.slots[slot_idx].as_ref()?;
    Some((
        slot.resource.clone(),
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: slot.format,
                Width: slot.width,
                Height: slot.height,
                Depth: 1,
                RowPitch: slot.row_pitch,
            },
        },
    ))
}
