//! Input for the phone's web apps while one is open, kept from the title:
//!
//! - the keyboard and the mouse: the game window is subclassed (its key, char,
//!   mouse and raw-input messages go to the web app instead), and `larp.exe`'s
//!   `GetAsyncKeyState` answers "up" for every key (and, once the app closes,
//!   for the keys still held then, until they are let go);
//! - the pad: larp's trainer page (`LARP_TRAINER=1`) gives the buttons, and
//!   while the page says a menu is open larp holds the D-pad, A, B, LB and RB
//!   back from the title. D-pad: cursor; A: click; B: back; LB / RB: scroll;
//! - an XInput pad (larp.exe's import of `XInputGetState`): read whole (the
//!   left stick moves the cursor) and given to the title at rest.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Input::Ime::{
    HIMC, IACE_DEFAULT, ImmAssociateContextEx, ImmCreateContext, ImmDestroyContext, ImmGetContext, ImmReleaseContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, VK_B, VK_CONTROL, VK_PROCESSKEY};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
use windows_sys::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, EnumWindows, GWLP_WNDPROC, GetClassNameW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindowThreadProcessId, HTCLIENT, IsWindow, IsWindowVisible, PostMessageW,
    RegisterWindowMessageW, SendMessageW, SetCursor, SetWindowLongPtrW, WM_CHAR, WM_IME_CHAR, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_INPUT, WM_INPUTLANGCHANGE, WM_KEYDOWN,
    WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WindowFromPoint,
};

use crate::phone_screen::{self, PhoneInput, diag_log};

// --- GetAsyncKeyState (larp.exe's import) ---

static REAL_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
/// Keys held when a web app closed: kept "up" for the title until let go.
static HELD_AT_CLOSE: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

type KeyStateFn = unsafe extern "system" fn(i32) -> i16;

pub unsafe fn hook_keyboard() {
    // SAFETY: the same signature as the import.
    match unsafe { crate::iat::patch_now("user32.dll", "GetAsyncKeyState", key_state as *const () as usize) } {
        Some(real) => REAL_KEY_STATE.store(real, Ordering::Release),
        None => diag_log("larp.exe imports no GetAsyncKeyState: the keyboard also reaches the title"),
    }
}

unsafe extern "system" fn key_state(vk: i32) -> i16 {
    // SAFETY: the real export, saved before ours replaced it.
    let real: KeyStateFn = unsafe { std::mem::transmute(REAL_KEY_STATE.load(Ordering::Acquire)) };
    let state = unsafe { real(vk) };
    let Some(held) = HELD_AT_CLOSE.get(vk as u8 as usize) else { return state };
    if phone_screen::is_capturing_input() {
        if state < 0 {
            held.store(true, Ordering::Relaxed);
        }
        return 0;
    }
    if held.load(Ordering::Relaxed) {
        if state < 0 {
            return 0;
        }
        held.store(false, Ordering::Relaxed);
    }
    state
}

// --- The pad through XInput (larp.exe's import of XInputGetState) ---

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XPad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    lx: i16,
    ly: i16,
    rx: i16,
    ry: i16,
}

#[repr(C)]
struct XState {
    packet: u32,
    pad: XPad,
}

type XInputFn = unsafe extern "system" fn(u32, *mut XState) -> u32;

static REAL_XINPUT: AtomicUsize = AtomicUsize::new(0);
/// The newest reading of a pad while an app is open, and when it was read.
static XPAD: std::sync::Mutex<Option<(XPad, Instant)>> = std::sync::Mutex::new(None);
/// Buttons held when the app closed: kept from the title until let go.
/// Turning the game's TV sound down: the pad, and since when.
static LOWER_SLOT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
static LOWER_FROM: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
const LOWER_PRESSES: u128 = 15;

/// Each pad's buttons when last read (for presses near the TV).
static XPREVIOUS: [std::sync::atomic::AtomicU16; 4] = [const { std::sync::atomic::AtomicU16::new(0) }; 4];
static XHELD: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

pub unsafe fn hook_pad() {
    // SAFETY: the same signature as the import.
    match unsafe { crate::iat::patch_now("xinput1_4.dll", "XInputGetState", xinput_state as *const () as usize) } {
        Some(real) => REAL_XINPUT.store(real, Ordering::Release),
        None => diag_log("larp.exe imports no XInputGetState: the pad's sticks do not move the phone's cursor"),
    }
}

unsafe extern "system" fn xinput_state(slot: u32, out: *mut XState) -> u32 {
    // SAFETY: the real export, saved before ours replaced it.
    let real: XInputFn = unsafe { std::mem::transmute(REAL_XINPUT.load(Ordering::Acquire)) };
    let rc = unsafe { real(slot, out) };
    if rc != 0 || out.is_null() {
        return rc;
    }
    // SAFETY: filled by the real call.
    let state = unsafe { &mut *out };
    if phone_screen::is_capturing_input() {
        let pad = state.pad;
        let active = pad.buttons != 0 || pad.lx.unsigned_abs() > 7000 || pad.ly.unsigned_abs() > 7000 || pad.ry.unsigned_abs() > 7000;
        let mut latest = XPAD.lock().unwrap_or_else(|e| e.into_inner());
        // The pad in use: the one pressed, or slot 0 when none is.
        if active || slot == 0 || latest.is_none_or(|(_, at)| at.elapsed() > Duration::from_millis(250)) {
            *latest = Some((pad, Instant::now()));
        }
        XHELD.fetch_or(pad.buttons, Ordering::Relaxed);
        // The title sees the pad at rest.
        state.pad = XPad::default();
    } else {
        // Near a TV with a channel on, the D-pad's up / down (the game's TV
        // volume) step the channel's volume instead. The first press (once
        // per channel-on: the TV's controls are then up) also turns the
        // game's own TV sound all the way down, with D-pad down presses.
        const UP: u16 = 0x1;
        const DOWN: u16 = 0x2;
        if let Some(previous) = XPREVIOUS.get(slot as usize) {
            let was = previous.swap(state.pad.buttons, Ordering::Relaxed);
            let pressed = state.pad.buttons & !was;
            if crate::tv_screen::near_and_on() {
                if pressed & UP != 0 {
                    crate::tv_screen::step_volume(1);
                }
                if pressed & DOWN != 0 {
                    crate::tv_screen::step_volume(-1);
                }
                if pressed & (UP | DOWN) != 0 && crate::tv_screen::lower_game_tv_once() {
                    LOWER_SLOT.store(slot, Ordering::Relaxed);
                    *LOWER_FROM.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    phone_screen::diag_log("TV: turning the game's TV sound down");
                }
                state.pad.buttons &= !(UP | DOWN);
            }
        }
        if LOWER_SLOT.load(Ordering::Relaxed) == slot {
            let mut from = LOWER_FROM.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = *from {
                // 15 presses: 90 ms down, 90 ms up.
                let step = at.elapsed().as_millis() / 90;
                if step >= 2 * LOWER_PRESSES {
                    *from = None;
                } else if step % 2 == 1 {
                    state.pad.buttons |= DOWN;
                }
            }
        }
        let held = XHELD.load(Ordering::Relaxed);
        if held != 0 {
            XHELD.store(held & state.pad.buttons, Ordering::Relaxed);
            state.pad.buttons &= !held;
        }
    }
    rc
}

/// Drives the phone from an XInput pad (ReVIctory's layout): left stick the
/// cursor, right stick / D-pad up-down / LB-RB scroll, D-pad left-right the
/// arrow keys, A click, B back, X search, Y play / pause, View closes.
struct XDrive {
    previous: u16,
    last: Instant,
    /// The right stick's last flick (-1, 0, 1), so one flick is one Short.
    flick: i32,
}

impl XDrive {
    /// Whether a pad was read lately (then it drives, not the trainer page).
    fn tick(&mut self) -> bool {
        const UP: u16 = 0x1;
        const DOWN: u16 = 0x2;
        const LEFT: u16 = 0x4;
        const RIGHT: u16 = 0x8;
        const VIEW: u16 = 0x20;
        const LB: u16 = 0x100;
        const RB: u16 = 0x200;
        const A: u16 = 0x1000;
        const B: u16 = 0x2000;
        const X: u16 = 0x4000;
        const Y: u16 = 0x8000;
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().clamp(0.001, 0.05);
        self.last = now;
        let Some((pad, at)) = *XPAD.lock().unwrap_or_else(|e| e.into_inner()) else { return false };
        if at.elapsed() > Duration::from_millis(250) || !phone_screen::is_capturing_input() {
            self.previous = 0;
            return false;
        }
        let axis = |v: i16, dead: f32| {
            let f = v as f32 / 32767.0;
            if f.abs() < dead { 0.0 } else { (f - dead * f.signum()) / (1.0 - dead) }
        };
        let (lx, ly) = (axis(pad.lx, 0.18), -axis(pad.ly, 0.18));
        if lx != 0.0 || ly != 0.0 {
            // Faster the further the stick: about the screen's width in 1.3 s.
            let speed = 0.75 * dt * (lx * lx + ly * ly).sqrt().max(0.35);
            let len = (lx * lx + ly * ly).sqrt().max(1e-3);
            move_pad_pointer(lx / len * speed, ly / len * speed * 0.5625);
        }
        let b = pad.buttons;
        let pressed = b & !self.previous;
        if phone_screen::on_shorts() {
            // A Short a press: D-pad up / down, LB / RB, or a flick of the right stick.
            let ry = axis(pad.ry, 0.2);
            let flick = if ry > 0.6 { -1 } else if ry < -0.6 { 1 } else { 0 };
            let step = if pressed & (DOWN | RB) != 0 {
                1
            } else if pressed & (UP | LB) != 0 {
                -1
            } else if flick != 0 && self.flick == 0 {
                flick
            } else {
                0
            };
            self.flick = flick;
            if step != 0 {
                phone_screen::push_input(PhoneInput::Short(step));
            }
        } else {
            self.flick = 0;
        }
        let mut scroll = if phone_screen::on_shorts() { 0.0 } else { axis(pad.ry, 0.2) * 900.0 * dt };
        if !phone_screen::on_shorts() {
            if b & UP != 0 || b & LB != 0 {
                scroll += 650.0 * dt;
            }
            if b & DOWN != 0 || b & RB != 0 {
                scroll -= 650.0 * dt;
            }
        }
        if scroll.abs() >= 1.0 {
            phone_screen::push_input(PhoneInput::PadScroll(scroll as i32));
        }
        let released = self.previous & !b;
        let tap = |vk: u16| {
            phone_screen::push_input(PhoneInput::Key { vk, down: true });
            phone_screen::push_input(PhoneInput::Key { vk, down: false });
        };
        if pressed & LEFT != 0 {
            tap(0x25);
        }
        if pressed & RIGHT != 0 {
            tap(0x27);
        }
        if pressed & A != 0 {
            phone_screen::push_input(PhoneInput::PadClick(true));
        }
        if released & A != 0 {
            phone_screen::push_input(PhoneInput::PadClick(false));
        }
        if pressed & B != 0 {
            phone_screen::push_input(PhoneInput::PadBack);
        }
        if pressed & X != 0 {
            phone_screen::push_input(PhoneInput::PadSearch);
        }
        if pressed & Y != 0 {
            phone_screen::push_input(PhoneInput::PadPlayPause);
        }
        if pressed & VIEW != 0 {
            phone_screen::open_app(phone_screen::PhoneApp::None);
        }
        self.previous = b;
        true
    }
}

// --- The game window ---

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static PREVIOUS_PROC: AtomicIsize = AtomicIsize::new(0);
/// When raw mouse input last came (ms since start); while recent, the
/// window's own mouse messages are not used (the cursor is captured).
static RAW_MOUSE_MS: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();
static INPUT_MODE_MESSAGE: OnceLock<u32> = OnceLock::new();
static LAST_MOUSE_INPUT: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct RestoredIme {
    window: HWND,
    owned: HIMC,
}

thread_local! {
    static RESTORED_IME: Cell<Option<RestoredIme>> = const { Cell::new(None) };
    static IME_COMPOSING: Cell<bool> = const { Cell::new(false) };
    static LEAD_SURROGATE: Cell<Option<u16>> = const { Cell::new(None) };
    static HISTORY_KEY_HELD: Cell<bool> = const { Cell::new(false) };
}

fn now_ms() -> u64 {
    1 + START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn move_pad_pointer(dx: f32, dy: f32) {
    let last_mouse = LAST_MOUSE_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    if last_mouse.is_some_and(|last| last.elapsed() < Duration::from_millis(350)) {
        return;
    }
    let (nx, ny) = phone_screen::move_cursor_delta(dx, dy);
    phone_screen::push_input(PhoneInput::MouseMove { nx, ny });
}

fn with_mouse_pointer(action: impl FnOnce()) {
    let mut last_mouse = LAST_MOUSE_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    *last_mouse = Some(Instant::now());
    action();
}

pub(crate) fn has_game_window() -> bool {
    !game_window().is_null()
}

fn game_window() -> HWND {
    WINDOW.load(Ordering::Acquire) as HWND
}

/// Apply input changes on the thread that owns the game window and IME context.
pub(crate) fn update_input_mode() {
    let hwnd = game_window();
    if hwnd.is_null() {
        return;
    }
    let message = *INPUT_MODE_MESSAGE.get_or_init(|| {
        let name: Vec<_> = "LarpCity.PhoneWeb.InputMode".encode_utf16().chain([0]).collect();
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    });
    if message != 0 {
        unsafe { PostMessageW(hwnd, message, 0, 0) };
    }
}

fn has_ime_context(hwnd: HWND) -> bool {
    let context = unsafe { ImmGetContext(hwnd) };
    if context.is_null() {
        return false;
    }
    unsafe { ImmReleaseContext(hwnd, context) };
    true
}

fn update_ime(hwnd: HWND, enabled: bool) {
    let restored = RESTORED_IME.get().filter(|saved| saved.window == hwnd);
    if !enabled {
        IME_COMPOSING.set(false);
        LEAD_SURROGATE.set(None);
        HISTORY_KEY_HELD.set(false);
        if let Some(saved) = restored
            && unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), 0) } != 0
        {
            RESTORED_IME.set(None);
            if !saved.owned.is_null() {
                unsafe { ImmDestroyContext(saved.owned) };
            }
        }
        return;
    }

    // Keep any context already assigned by the user. Larp ordinarily
    // removes its association to prevent IME hotkeys during gameplay.
    if has_ime_context(hwnd) {
        return;
    }

    let owned = restored.map_or(std::ptr::null_mut(), |saved| saved.owned);
    if owned.is_null()
        && unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), IACE_DEFAULT) } != 0
        && has_ime_context(hwnd)
    {
        RESTORED_IME.set(Some(RestoredIme { window: hwnd, owned }));
        return;
    }

    // A window can lack a thread-default context. Give it one for the
    // lifetime of the phone app, then free it when the app releases input.
    let context = if owned.is_null() { unsafe { ImmCreateContext() } } else { owned };
    if !context.is_null() {
        if unsafe { ImmAssociateContextEx(hwnd, context, 0) } != 0 {
            RESTORED_IME.set(Some(RestoredIme { window: hwnd, owned: context }));
        } else if owned.is_null() {
            unsafe { ImmDestroyContext(context) };
        }
    }
}

fn refresh_client_cursor(hwnd: HWND) {
    let mut point = POINT::default();
    let mut rect = RECT::default();
    unsafe {
        if GetForegroundWindow() == hwnd
            && GetCursorPos(&mut point) != 0
            && WindowFromPoint(point) == hwnd
            && ScreenToClient(hwnd, &mut point) != 0
            && GetClientRect(hwnd, &mut rect) != 0
            && (rect.left..rect.right).contains(&point.x)
            && (rect.top..rect.bottom).contains(&point.y)
        {
            SendMessageW(hwnd, WM_SETCURSOR, hwnd as WPARAM, HTCLIENT as LPARAM);
        }
    }
}

fn capture_character(unit: u16) {
    if (0xd800..=0xdbff).contains(&unit) {
        LEAD_SURROGATE.set(Some(unit));
        return;
    }
    let units = LEAD_SURROGATE.replace(None).into_iter().chain([unit]);
    for ch in char::decode_utf16(units).filter_map(Result::ok) {
        if !ch.is_control() {
            phone_screen::push_input(PhoneInput::Char(ch));
        }
    }
}

unsafe extern "system" fn find_window(hwnd: HWND, best: LPARAM) -> i32 {
    let mut pid = 0;
    // SAFETY: plain window queries.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != std::process::id() || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) as usize;
        if String::from_utf16_lossy(&class[..n]).starts_with("VictoryPhone") {
            return 1;
        }
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
        let best = &mut *(best as *mut (HWND, i64));
        if area > best.1 {
            *best = (hwnd, area);
        }
    }
    1
}

fn subclass() {
    let current = WINDOW.load(Ordering::Acquire) as HWND;
    // SAFETY: a plain query.
    if !current.is_null() && unsafe { IsWindow(current) } != 0 {
        return;
    }
    let mut best: (HWND, i64) = (std::ptr::null_mut(), 0);
    // SAFETY: the callback only reads windows and writes `best`.
    unsafe { EnumWindows(Some(find_window), (&raw mut best) as LPARAM) };
    if best.0.is_null() || best.1 < 320 * 240 {
        return;
    }
    // SAFETY: a window of this process; ours calls the one it replaces.
    let previous = unsafe { SetWindowLongPtrW(best.0, GWLP_WNDPROC, window_proc as *const () as isize) };
    if previous == 0 {
        return;
    }
    PREVIOUS_PROC.store(previous, Ordering::Release);
    WINDOW.store(best.0 as isize, Ordering::Release);
    update_input_mode();
    diag_log(&format!("game window {:p} subclassed", best.0));
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let capturing = phone_screen::is_capturing_input();
    if INPUT_MODE_MESSAGE.get().is_some_and(|&id| id != 0 && id == message) {
        update_ime(hwnd, capturing && unsafe { GetFocus() } == hwnd);
        if !capturing {
            RAW_MOUSE_MS.store(0, Ordering::Relaxed);
            *LAST_MOUSE_INPUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        refresh_client_cursor(hwnd);
        return 0;
    }

    if matches!(message, WM_KILLFOCUS | WM_NCDESTROY) {
        update_ime(hwnd, false);
        if message == WM_NCDESTROY {
            WINDOW.store(0, Ordering::Release);
        }
    }
    if capturing && let Some(answer) = unsafe { capture(hwnd, message, wparam, lparam) } {
        return answer;
    }

    let previous = PREVIOUS_PROC.load(Ordering::Acquire);
    // SAFETY: the window procedure ours replaced.
    let result = unsafe { CallWindowProcW(std::mem::transmute::<isize, windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC>(previous), hwnd, message, wparam, lparam) };
    if matches!(message, WM_SETFOCUS | WM_INPUTLANGCHANGE) && capturing && unsafe { GetFocus() } == hwnd {
        // Larp detaches IME on focus. A language change may also create a context.
        update_ime(hwnd, true);
    }
    result
}

/// A message for the open web app; `None` lets the title have it.
unsafe fn capture(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    const VK_ESCAPE: usize = 0x1B;
    let norm = |lp: LPARAM| {
        let mut rect = RECT::default();
        // SAFETY: a plain query.
        unsafe { GetClientRect(hwnd, &mut rect) };
        let w = (rect.right - rect.left).max(1) as f32;
        let h = (rect.bottom - rect.top).max(1) as f32;
        let x = (lp as u16 as i16) as f32;
        let y = ((lp >> 16) as u16 as i16) as f32;
        ((x / w).clamp(0.0, 1.0), (y / h).clamp(0.0, 1.0))
    };
    let last_raw = RAW_MOUSE_MS.load(Ordering::Relaxed);
    let raw_recent = last_raw != 0 && now_ms().saturating_sub(last_raw) < 2000;
    match message {
        WM_SETCURSOR if lparam as u16 == HTCLIENT as u16 && unsafe { GetForegroundWindow() } == hwnd => {
            // The phone renders the only pointer. Leave the system cursor
            // in charge of other windows, the title bar and IME candidates.
            unsafe { SetCursor(std::ptr::null_mut()) };
            Some(1)
        }
        WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
            IME_COMPOSING.set(message == WM_IME_STARTCOMPOSITION);
            Some(unsafe { DefWindowProcW(hwnd, message, wparam, lparam) })
        }
        WM_IME_CHAR | WM_IME_COMPOSITION | WM_IME_NOTIFY | WM_IME_SETCONTEXT => {
            // DefWindowProc provides the native candidate UI and translates
            // committed text into WM_CHAR for this Unicode window.
            Some(unsafe { DefWindowProcW(hwnd, message, wparam, lparam) })
        }
        WM_KEYUP if wparam == usize::from(VK_B) && HISTORY_KEY_HELD.replace(false) => Some(0),
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
            if wparam == usize::from(VK_PROCESSKEY) || IME_COMPOSING.get() =>
        {
            Some(0)
        }
        WM_KEYDOWN if wparam == usize::from(VK_B)
            && (HISTORY_KEY_HELD.get() || unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0) =>
        {
            HISTORY_KEY_HELD.set(true);
            if lparam & (1 << 30) == 0 {
                phone_screen::push_input(PhoneInput::HistoryBack);
            }
            Some(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if wparam as i32 == crate::toggle_key() {
                return None;
            }
            const VK_UP: usize = 0x26;
            const VK_DOWN: usize = 0x28;
            if wparam == VK_ESCAPE {
                phone_screen::open_app(phone_screen::PhoneApp::None);
            } else if (wparam == VK_UP || wparam == VK_DOWN) && phone_screen::on_shorts() {
                // One Short a press (not again while the key repeats).
                if lparam & (1 << 30) == 0 {
                    phone_screen::push_input(PhoneInput::Short(if wparam == VK_DOWN { 1 } else { -1 }));
                }
            } else {
                phone_screen::push_input(PhoneInput::Key { vk: wparam as u16, down: true });
            }
            Some(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            phone_screen::push_input(PhoneInput::Key { vk: wparam as u16, down: false });
            Some(0)
        }
        WM_CHAR => {
            if !HISTORY_KEY_HELD.get() || !matches!(wparam as u16, 0x42 | 0x62) {
                capture_character(wparam as u16);
            }
            Some(0)
        }
        WM_INPUT => {
            if unsafe { GetForegroundWindow() } == hwnd {
                // SAFETY: the raw input handle belongs to this message.
                unsafe { raw_mouse(lparam as HRAWINPUT) };
            }
            // The default procedure frees the input; the title never sees it.
            Some(unsafe { DefWindowProcW(hwnd, message, wparam, lparam) })
        }
        WM_MOUSEMOVE if !raw_recent => {
            let (nx, ny) = norm(lparam);
            with_mouse_pointer(|| {
                phone_screen::set_cursor_norm(nx, ny, true);
                phone_screen::push_input(PhoneInput::MouseMove { nx, ny });
            });
            Some(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP if !raw_recent => {
            let (nx, ny) = norm(lparam);
            with_mouse_pointer(|| {
                phone_screen::set_cursor_norm(nx, ny, true);
                phone_screen::push_input(PhoneInput::MouseButton {
                    nx,
                    ny,
                    down: matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN),
                    right: matches!(message, WM_RBUTTONDOWN | WM_RBUTTONUP),
                });
            });
            Some(0)
        }
        WM_MOUSEWHEEL if !raw_recent => {
            with_mouse_pointer(|| {
                phone_screen::push_input(PhoneInput::MouseWheel { delta_y: (wparam >> 16) as u16 as i16 as i32 });
            });
            Some(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEWHEEL => Some(0),
        _ => None,
    }
}

/// Relative raw mouse motion moves the phone's cursor; its buttons click.
unsafe fn raw_mouse(handle: HRAWINPUT) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: a buffer of `size` bytes.
    let got = unsafe {
        GetRawInputData(handle, RID_INPUT, (&raw mut raw).cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if got == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    // SAFETY: a mouse packet.
    let (mouse, buttons) = unsafe { (raw.data.mouse, raw.data.mouse.Anonymous.Anonymous) };
    const ABSOLUTE: u16 = 0x1;
    const WHEEL: u16 = 0x400;
    let flags = buttons.usButtonFlags;
    let moved = mouse.lLastX != 0 || mouse.lLastY != 0;
    // Absolute devices use the normal window mouse messages instead.
    if mouse.usFlags & ABSOLUTE != 0 || (!moved && flags & (0xf | WHEEL) == 0) {
        return;
    }
    RAW_MOUSE_MS.store(now_ms(), Ordering::Relaxed);
    with_mouse_pointer(|| {
        if moved {
            // About a phone screen's width for 700 counts.
            let (nx, ny) = phone_screen::move_cursor_delta(mouse.lLastX as f32 / 700.0, mouse.lLastY as f32 / 1200.0);
            phone_screen::push_input(PhoneInput::MouseMove { nx, ny });
        }
        let (nx, ny, _) = phone_screen::cursor_norm();
        for (bit, down, right) in [(0x1, true, false), (0x2, false, false), (0x4, true, true), (0x8, false, true)] {
            if flags & bit != 0 {
                phone_screen::push_input(PhoneInput::MouseButton { nx, ny, down, right });
            }
        }
        if flags & WHEEL != 0 {
            phone_screen::push_input(PhoneInput::MouseWheel { delta_y: buttons.usButtonData as i16 as i32 });
        }
    });
}

// --- The pad, through larp's trainer page ---

#[repr(C)]
struct Page {
    magic: AtomicU32,
    version: AtomicU32,
    buttons: AtomicU32,
    menu_open: AtomicU32,
    heartbeat: AtomicU32,
}

/// Where larp maps the page ("ZROX"), and its magic.
const PAGE_ADDRESS: usize = 0x5A52_4F58_0000;
const PAGE_MAGIC: u32 = 0x5A52_4F58;
const A: u32 = 0x4;
const B: u32 = 0x8;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LB: u32 = 0x400;
const RB: u32 = 0x800;
/// The buttons larp holds back while the page's menu is open.
const HELD: u32 = A | B | UP | DOWN | LEFT | RIGHT | LB | RB;

fn page() -> Option<&'static Page> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: a query of an address, mapped or not.
    let n = unsafe { VirtualQuery(PAGE_ADDRESS as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if n == 0 || info.State != MEM_COMMIT || info.Protect != PAGE_READWRITE {
        return None;
    }
    // SAFETY: committed and writable; larp only keeps atomics there.
    let page = unsafe { &*(PAGE_ADDRESS as *const Page) };
    (page.magic.load(Ordering::Acquire) == PAGE_MAGIC).then_some(page)
}

struct Pad {
    previous: u32,
    holding: bool,
    beat: u32,
    last: Instant,
}

impl Pad {
    fn tick(&mut self, page: &Page) {
        let buttons = page.buttons.load(Ordering::Acquire);
        let capturing = phone_screen::is_capturing_input();
        // Held while an app is open, and after it closes until the buttons
        // held then are let go (B that closed it must not reach the title).
        let hold = capturing || (self.holding && buttons & HELD != 0);
        if hold {
            self.beat = self.beat.wrapping_add(1);
            page.heartbeat.store(self.beat, Ordering::Release);
            page.menu_open.store(1, Ordering::Release);
        } else if self.holding {
            page.menu_open.store(0, Ordering::Release);
        }
        self.holding = hold;
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().clamp(0.001, 0.05);
        self.last = now;
        if capturing {
            let pressed = buttons & !self.previous;
            let released = self.previous & !buttons;
            let speed = 0.55 * dt;
            let dx = (buttons & RIGHT != 0) as i32 - (buttons & LEFT != 0) as i32;
            let dy = (buttons & DOWN != 0) as i32 - (buttons & UP != 0) as i32;
            if dx != 0 || dy != 0 {
                move_pad_pointer(dx as f32 * speed, dy as f32 * speed * 0.6);
            }
            if phone_screen::on_shorts() {
                if pressed & (DOWN | RB) != 0 {
                    phone_screen::push_input(PhoneInput::Short(1));
                } else if pressed & (UP | LB) != 0 {
                    phone_screen::push_input(PhoneInput::Short(-1));
                }
            }
            let scroll = if phone_screen::on_shorts() { 0 } else { (buttons & LB != 0) as i32 - (buttons & RB != 0) as i32 };
            if scroll != 0 {
                phone_screen::push_input(PhoneInput::PadScroll((scroll as f32 * 900.0 * dt) as i32));
            }
            if pressed & A != 0 {
                phone_screen::push_input(PhoneInput::PadClick(true));
            }
            if released & A != 0 {
                phone_screen::push_input(PhoneInput::PadClick(false));
            }
            if pressed & B != 0 {
                phone_screen::push_input(PhoneInput::PadBack);
            }
        }
        self.previous = buttons;
    }
}

/// Ctrl+F12 (with the game in front): a 3-second texture scan in the log.
fn scan_key(was_down: &mut bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_F12};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0;
    // SAFETY: plain queries (our own import, not the title's).
    let down = unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        pid == std::process::id() && GetAsyncKeyState(VK_F12.into()) < 0 && GetAsyncKeyState(VK_CONTROL.into()) < 0
    };
    if down && !*was_down {
        crate::d3d::start_scan();
    }
    *was_down = down;
}

/// Starts the thread that subclasses the game window and reads the pad.
pub fn start() {
    let spawned = std::thread::Builder::new().name("larp-phone-web input".into()).spawn(|| {
        let mut pad = Pad { previous: 0, holding: false, beat: 0, last: Instant::now() };
        let mut xdrive = XDrive { previous: 0, last: Instant::now(), flick: 0 };
        let mut scan_was_down = false;
        let mut said_no_page = false;
        let mut last_window_check = Instant::now() - Duration::from_secs(5);
        loop {
            if last_window_check.elapsed() >= Duration::from_secs(1) {
                last_window_check = Instant::now();
                subclass();
            }
            let by_xinput = xdrive.tick();
            match page() {
                // An XInput pad drives the phone (and is held from the title
                // by the import): the trainer page is only for other pads.
                Some(page) if by_xinput => {
                    if pad.holding {
                        page.menu_open.store(0, Ordering::Release);
                        pad.holding = false;
                    }
                }
                Some(page) => pad.tick(page),
                None if by_xinput => {}
                None if phone_screen::is_capturing_input() && !said_no_page => {
                    said_no_page = true;
                    diag_log("no trainer page (LARP_TRAINER=1 not set?): the pad drives the game, not the phone");
                }
                None => {}
            }
            scan_key(&mut scan_was_down);
            let open = phone_screen::is_browser_open();
            std::thread::sleep(Duration::from_millis(if open || pad.holding { 8 } else { 50 }));
        }
    });
    if let Err(e) = spawned {
        diag_log(&format!("input thread not started: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows desktop with IME"]
    fn phone_ime_restores_and_releases_the_default_context() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        let class: Vec<_> = "STATIC".encode_utf16().chain([0]).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0, class.as_ptr(), std::ptr::null(), WS_POPUP,
                0, 0, 40, 40, std::ptr::null_mut(), std::ptr::null_mut(),
                std::ptr::null_mut(), std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "could not create IME test window");
        assert_ne!(unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), 0) }, 0);
        assert!(unsafe { ImmGetContext(hwnd) }.is_null());

        update_ime(hwnd, true);
        let context = unsafe { ImmGetContext(hwnd) };
        assert!(!context.is_null(), "the phone did not restore the default IME context");
        unsafe { ImmReleaseContext(hwnd, context) };
        update_ime(hwnd, false);
        assert!(unsafe { ImmGetContext(hwnd) }.is_null());
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn routes_phone_text_pointer_and_back_shortcut() {
        let _ = phone_screen::take_inputs();
        capture_character(0x4e2d);
        capture_character(0xd83d);
        capture_character(0xde42);
        capture_character(0xfeff);
        capture_character(0xd800);
        capture_character(u16::from(b'a'));
        let chars: String = phone_screen::take_inputs()
            .into_iter()
            .filter_map(|event| match event {
                PhoneInput::Char(ch) => Some(ch),
                _ => None,
            })
            .collect();
        assert_eq!(chars, "\u{4e2d}\u{1f642}\u{feff}a");

        phone_screen::set_cursor_norm(0.5, 0.5, true);
        with_mouse_pointer(|| phone_screen::set_cursor_norm(0.25, 0.75, true));
        move_pad_pointer(0.25, -0.25);
        assert_eq!(phone_screen::cursor_norm(), (0.25, 0.75, true));
        *LAST_MOUSE_INPUT.lock().unwrap() = None;
        move_pad_pointer(0.25, -0.25);
        assert_eq!(phone_screen::cursor_norm(), (0.5, 0.5, true));
        assert!(matches!(phone_screen::take_inputs().as_slice(), [PhoneInput::MouseMove { .. }]));

        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
        let mut original_keys = [0; 256];
        assert_ne!(unsafe { GetKeyboardState(original_keys.as_mut_ptr()) }, 0);
        let mut keys = original_keys;
        keys[usize::from(VK_CONTROL)] = 0x80;
        let hwnd = std::ptr::null_mut();
        for vk in [8usize,13] {
            assert_eq!(unsafe { capture(hwnd, WM_KEYDOWN, vk, 0) }, Some(0));
            assert_eq!(unsafe { capture(hwnd, WM_CHAR, vk, 0) }, Some(0));
            assert_eq!(unsafe { capture(hwnd, WM_KEYUP, vk, 0) }, Some(0));
            assert!(matches!(phone_screen::take_inputs().as_slice(),
                [PhoneInput::Key{vk:a,down:true},PhoneInput::Key{vk:b,down:false}] if *a == vk as u16 && a==b));
        }
        let b = usize::from(VK_B);
        unsafe {
            assert_ne!(SetKeyboardState(keys.as_ptr()), 0);
            assert_eq!(capture(hwnd, WM_KEYDOWN, b, 0), Some(0));
            assert_eq!(capture(hwnd, WM_KEYDOWN, b, 1 << 30), Some(0));
            assert_ne!(SetKeyboardState(original_keys.as_ptr()), 0);
            assert_eq!(capture(hwnd, WM_CHAR, usize::from(b'b'), 0), Some(0));
            assert_eq!(capture(hwnd, WM_KEYUP, b, 0), Some(0));
        }
        assert!(matches!(phone_screen::take_inputs().as_slice(), [PhoneInput::HistoryBack]));
    }
}