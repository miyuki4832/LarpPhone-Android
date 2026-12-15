//! Offscreen Edge WebView2 host for the phone's mobile Bing search.
//! Captures a portrait web viewport and sends gamepad and desktop input
//! to the focused page using the Chrome DevTools Protocol.

use std::cell::Cell;
use std::ffi::{OsStr, c_void};
use std::rc::Rc;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::phone_screen::{self, PhoneApp, PhoneInput};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HBITMAP, HDC, SelectObject,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetWindowThreadProcessId, HWND_BOTTOM, LWA_ALPHA, MSG, PM_REMOVE,
    PeekMessageW, RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetLayeredWindowAttributes, SetWindowPos, TranslateMessage, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use windows_sys::core::{BOOL, GUID};

/// Capture dimensions: exact 9:16 portrait (half-res of `864x1536`, super crisp
/// and fast to capture & upload at 30 FPS).
const VIEW_W: i32 = 432;
const VIEW_H: i32 = 768;

/// `PW_RENDERFULLCONTENT` (captures DirectComposition / Chromium WebView2 content).
const PW_RENDERFULLCONTENT: u32 = 2;

const BING_URL: &str = "https://cn.bing.com/";
const MUSIC_URL: &str = "https://y.music.163.com/m/";
const NHK_URL: &str = "https://news.web.nhk/newsweb";
fn home_url(app: PhoneApp) -> Option<&'static str> {
    match app {
        PhoneApp::Bing => Some(BING_URL),
        PhoneApp::Music => Some(MUSIC_URL),
        PhoneApp::Nhk => Some(NHK_URL),
        PhoneApp::None | PhoneApp::Android => None,
    }
}
const MOBILE_USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";

const IID_IUNKNOWN: GUID = GUID {
    data1: 0x00000000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const IID_ICOREWEBVIEW2_ENVIRONMENT_OPTIONS: GUID = GUID {
    data1: 0x2fde08a8,
    data2: 0x1e9a,
    data3: 0x4766,
    data4: [0x8c, 0x05, 0x95, 0xa9, 0xce, 0xb9, 0xd1, 0xc5],
};

const IID_ICOREWEBVIEW2_SETTINGS2: GUID = GUID {
    data1: 0xee9a0f68,
    data2: 0xf46c,
    data3: 0x4e32,
    data4: [0xac, 0x23, 0xef, 0x8c, 0xac, 0x22, 0x4d, 0x2a],
};

const BROWSER_ARGS: &str = concat!(
    "--disable-features=CalculateNativeWinOcclusion ",
    "--disable-backgrounding-occluded-windows ",
    "--disable-renderer-backgrounding ",
    "--disable-background-timer-throttling ",
    "--autoplay-policy=no-user-gesture-required"
);

/// Injected into every document before YouTube's scripts run so offscreen/occluded
/// WebView2 never triggers mobile YouTube's background-play auto-pause, and so
/// timeline seeks recover smoothly instead of stalling on an infinite buffer.
/// Marks the page's title with U+2063 (invisible) while the mouse is over
/// something clickable, for the cursor's hand (read by `pointer_hover`).
const HOVER_SCRIPT: &str = r#"(function(){
  var M = '\u2063', S = '\u2064', over = false;
  function shorts() { return location.pathname.indexOf('/shorts') === 0; }
  var SEL = 'a[href],button,input,select,textarea,label,summary,[onclick],[role=button],[role=link],[role=tab],[role=menuitem],[role=option],[role=checkbox],[role=switch],[tabindex]:not([tabindex="-1"])';
  function clickable(el) {
    for (var n = 0; el && el.nodeType === 1 && n < 12; el = el.parentElement, n++) {
      try {
        if (el.matches(SEL)) return true;
        if (getComputedStyle(el).cursor === 'pointer') return true;
      } catch (e) {}
    }
    return false;
  }
  function mark() {
    var t = (document.title || '').replace(/^[\u2063\u2064]+/, '');
    var want = (over ? M : '') + (shorts() ? S : '') + t;
    if (document.title !== want) document.title = want;
  }
  setInterval(mark, 400);
  // The next (1) or previous (-1) Short: the scroller under the screen's
  // centre goes one screen on (it snaps to the Short); else the arrow key.
  window.__larpShort = function (d) {
    var el = document.elementFromPoint(innerWidth / 2, innerHeight / 2), box = null;
    for (; el && el.nodeType === 1; el = el.parentElement) {
      var oy = getComputedStyle(el).overflowY;
      if ((oy === 'auto' || oy === 'scroll') && el.scrollHeight > el.clientHeight + 10) { box = el; break; }
    }
    box = box || document.scrollingElement || document.documentElement;
    var before = box.scrollTop;
    box.scrollBy({ top: d * box.clientHeight, behavior: 'smooth' });
    setTimeout(function () {
      if (Math.abs(box.scrollTop - before) < 4) {
        var k = d > 0 ? 'ArrowDown' : 'ArrowUp', code = d > 0 ? 40 : 38;
        var t = document.activeElement || document.body;
        ['keydown', 'keyup'].forEach(function (type) {
          t.dispatchEvent(new KeyboardEvent(type, { key: k, code: k, keyCode: code, which: code, bubbles: true }));
        });
      }
    }, 350);
  };
  document.addEventListener('mousemove', function (e) {
    var now = clickable(e.target);
    if (now !== over || (over && (document.title || '').charAt(0) !== M)) { over = now; mark(); }
  }, true);
})();"#;

const ANTI_PAUSE_SCRIPT: &str = r#"(function(){
  try {
    Object.defineProperty(document, 'hidden', { get: function(){ return false; }, configurable: true });
    Object.defineProperty(document, 'webkitHidden', { get: function(){ return false; }, configurable: true });
    Object.defineProperty(document, 'visibilityState', { get: function(){ return 'visible'; }, configurable: true });
    Object.defineProperty(document, 'webkitVisibilityState', { get: function(){ return 'visible'; }, configurable: true });
    document.hasFocus = function(){ return true; };
    // Match `window.screen` & `window.outer*` to our 432x768 phone viewport:
    // mobile YouTube checks `(outerWidth*outerHeight)/(screen.width*screen.height) < 0.33`
    // and treats a 432x768 window on a desktop monitor as unauthorized PiP,
    // calling `pauseVideo()` on every `timeupdate` (~250ms)!
    var vw = function(){ return window.innerWidth || 432; };
    var vh = function(){ return window.innerHeight || 768; };
    Object.defineProperty(window.screen, 'width', { get: vw, configurable: true });
    Object.defineProperty(window.screen, 'height', { get: vh, configurable: true });
    Object.defineProperty(window.screen, 'availWidth', { get: vw, configurable: true });
    Object.defineProperty(window.screen, 'availHeight', { get: vh, configurable: true });
    Object.defineProperty(window, 'outerWidth', { get: vw, configurable: true });
    Object.defineProperty(window, 'outerHeight', { get: vh, configurable: true });
    var stop = function(e){ e.stopImmediatePropagation(); };
    document.addEventListener('visibilitychange', stop, true);
    document.addEventListener('webkitvisibilitychange', stop, true);
    window.addEventListener('blur', stop, true);
    window.addEventListener('pagehide', stop, true);
    window.addEventListener('freeze', stop, true);

    // Cap YouTube media volume to 50% so it blends nicely with GTA VI audio
    // (not the TV's channels: their volume is the TV's own).
    if (!window.__larpNoCap) try {
      var volDesc = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'volume');
      if (volDesc && volDesc.get && volDesc.set) {
        Object.defineProperty(HTMLMediaElement.prototype, 'volume', {
          configurable: true,
          get: function() { return Math.min(1, volDesc.get.call(this) * 2); },
          set: function(val) {
            var n = Number(val);
            if (!isFinite(n)) n = 1;
            volDesc.set.call(this, Math.max(0, Math.min(1, n)) * 0.5);
          }
        });
      }
      var enforceVol = function(el) {
        if (el && volDesc && volDesc.get && volDesc.set && volDesc.get.call(el) > 0.51) {
          volDesc.set.call(el, 0.5);
        }
      };
      document.addEventListener('play', function(e) { enforceVol(e.target); }, true);
      document.addEventListener('loadedmetadata', function(e) { enforceVol(e.target); }, true);
    } catch (_) {}

    if (!/(^|\.)youtube\.com$/i.test(location.hostname)) return;

    function activeVideo() {
      var vids = document.querySelectorAll('video');
      if (!vids.length) return null;
      if (vids.length === 1) return vids[0];
      var cy = window.innerHeight * 0.5;
      var best = null;
      var bestDist = 1e9;
      for (var i = 0; i < vids.length; i++) {
        var r = vids[i].getBoundingClientRect();
        if (r.width < 40 || r.height < 40) continue;
        var mid = (r.top + r.bottom) * 0.5;
        var d = Math.abs(mid - cy);
        if (d < bestDist) { bestDist = d; best = vids[i]; }
      }
      return best || vids[0];
    }

    window.__ytAppClosed = false;

    // Direct click-to-seek on mobile YouTube's timeline bar so tapping any
    // point on the scrubber jumps cleanly without mobile-touch-drag stalls.
    function findScrubber(x, y) {
      var sels = [
        '.progress-bar-line',
        '.ytProgressBarLineProgressBarLine',
        'ytm-progress-bar',
        '.ytp-progress-bar',
        '.player-controls-bottom [role="slider"]',
        '[role="slider"]'
      ];
      for (var i = 0; i < sels.length; i++) {
        var els = document.querySelectorAll(sels[i]);
        for (var j = 0; j < els.length; j++) {
          var r = els[j].getBoundingClientRect();
          if (r.width >= 80 && x >= r.left - 8 && x <= r.right + 8 && y >= r.top - 18 && y <= r.bottom + 18) {
            return r;
          }
        }
      }
      return null;
    }
    function seekVideoTo(v, target) {
      if (!v || !v.duration || !isFinite(v.duration)) return;
      var clamped = Math.max(0, Math.min(v.duration - 0.5, target));
      var wasPaused = v.paused;
      try { v.currentTime = clamped; } catch (_) {}
      if (!wasPaused) {
        var p = v.play();
        if (p && p.catch) p.catch(function(){});
      }
    }
    var swallowClick = false;
    window.addEventListener('mousedown', function(e) {
      var v = activeVideo();
      if (!v || !v.duration || !isFinite(v.duration)) return;
      var r = findScrubber(e.clientX, e.clientY);
      if (!r) return;
      var ratio = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width));
      seekVideoTo(v, ratio * v.duration);
      swallowClick = true;
      e.stopImmediatePropagation();
      e.preventDefault();
    }, true);
    window.addEventListener('mouseup', function(e) {
      if (swallowClick) {
        e.stopImmediatePropagation();
        e.preventDefault();
      }
    }, true);
    window.addEventListener('click', function(e) {
      if (swallowClick) {
        swallowClick = false;
        e.stopImmediatePropagation();
        e.preventDefault();
      }
    }, true);
    window.addEventListener('keydown', function(e) {
      var tag = (document.activeElement && document.activeElement.tagName || '').toLowerCase();
      if (tag === 'input' || tag === 'textarea') return;
      if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        var v = activeVideo();
        if (v && v.duration && isFinite(v.duration)) {
          seekVideoTo(v, v.currentTime + (e.key === 'ArrowRight' ? 10 : -10));
          e.stopImmediatePropagation();
          e.preventDefault();
        }
      }
    }, true);

    // Enable scrolling between YouTube Shorts on m.youtube.com/shorts using
    // mouse wheel / right stick / D-Pad Up & Down (throttled to 1 Short/flick).
    var lastShortStep = 0;
    window.addEventListener('wheel', function(e) {
      if (!location.pathname || location.pathname.indexOf('/shorts') !== 0) return;
      if (Math.abs(e.deltaY) < 4) return;
      var now = Date.now();
      if (now - lastShortStep < 420) {
        e.preventDefault();
        return;
      }
      lastShortStep = now;
      window.__ytUserPaused = false;
      var dir = e.deltaY > 0 ? 1 : -1;
      var btn = document.querySelector(
        dir > 0
          ? '#navigation-button-down button, button[aria-label*="Next video" i], button[aria-label="Next" i]'
          : '#navigation-button-up button, button[aria-label*="Previous video" i], button[aria-label="Previous" i]'
      );
      if (btn) {
        btn.click();
        e.preventDefault();
        return;
      }
      // Find the vertical scroll-snap container hosting the Shorts reel.
      var best = null;
      var els = document.querySelectorAll('#shorts-container, .reel-video-in-sequence, .reel-video-in-sequence-new, ytm-shorts, [role="main"], div');
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.clientHeight >= 250 && el.scrollHeight > el.clientHeight + 80) {
          var st = getComputedStyle(el);
          if (st.overflowY === 'auto' || st.overflowY === 'scroll' || st.scrollSnapType !== 'none') {
            best = el;
            break;
          }
        }
      }
      if (best) {
        best.scrollBy({ top: dir * best.clientHeight, behavior: 'smooth' });
      } else {
        window.scrollBy({ top: dir * window.innerHeight, behavior: 'smooth' });
      }
      // Once the reel settles on the newly centered Short, pause off-screen
      // reels and ensure the new active Short starts playing.
      setTimeout(function() {
        if (window.__ytAppClosed) return;
        var cur = activeVideo();
        var all = document.querySelectorAll('video');
        for (var k = 0; k < all.length; k++) {
          if (all[k] !== cur) {
            try { all[k].pause(); } catch (_) {}
          }
        }
        if (cur && cur.paused) {
          var p = cur.play();
          if (p && p.catch) p.catch(function(){});
        }
      }, 280);
      e.preventDefault();
    }, { passive: false, capture: true });

    // Watchdog for offscreen MSE seek stalls on normal (non-Shorts) videos.
    var lastTime = -1;
    var stallTicks = 0;
    var lastNudge = 0;
    setInterval(function(){
      if (window.__ytAppClosed) return;
      if (location.pathname && location.pathname.indexOf('/shorts') === 0) {
        stallTicks = 0;
        return;
      }
      var v = activeVideo();
      if (!v || v.ended || !v.duration || !isFinite(v.duration)) { stallTicks = 0; return; }
      var stuckSeeking = v.seeking || (!v.paused && v.readyState < 3 && Math.abs(v.currentTime - lastTime) < 0.01);
      lastTime = v.currentTime;
      if (stuckSeeking) {
        stallTicks++;
        var now = Date.now();
        if (stallTicks >= 4 && now - lastNudge > 3000) {
          lastNudge = now;
          stallTicks = 0;
          try {
            var t = v.currentTime;
            v.currentTime = Math.min(v.duration - 0.5, t + 0.05);
            var p = v.play();
            if (p && p.catch) p.catch(function(){});
          } catch (_) {}
        }
      } else {
        stallTicks = 0;
      }
    }, 550);
  } catch (_) {}
})();"#;

// (The Win32 spelling, kept for the signatures that mirror the COM API.)
#[allow(clippy::upper_case_acronyms)]
type HRESULT = i32;
const S_OK: HRESULT = 0;
const E_NOINTERFACE: HRESULT = -2147467262;
const E_POINTER: HRESULT = -2147467261;

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

/// Allocates a null-terminated UTF-16 string with `CoTaskMemAlloc` for COM getters.
unsafe fn alloc_com_wstr(s: &str) -> *mut u16 {
    let w = wide(s);
    let bytes = w.len() * std::mem::size_of::<u16>();
    let ptr = unsafe { CoTaskMemAlloc(bytes) }.cast::<u16>();
    if !ptr.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(w.as_ptr(), ptr, w.len()) };
    }
    ptr
}

/// Minimal `ICoreWebView2EnvironmentOptions` COM object so we can disable Chromium's
/// native Win32 occlusion tracker and background video throttling.
#[repr(C)]
struct EnvOptions {
    vtable: *const EnvOptionsVtbl,
    refs: AtomicU32,
    target_version: String,
}

#[repr(C)]
struct EnvOptionsVtbl {
    qi: unsafe extern "system" fn(*mut EnvOptions, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut EnvOptions) -> u32,
    release: unsafe extern "system" fn(*mut EnvOptions) -> u32,
    get_additional_args: unsafe extern "system" fn(*mut EnvOptions, *mut *mut u16) -> HRESULT,
    put_additional_args: unsafe extern "system" fn(*mut EnvOptions, *const u16) -> HRESULT,
    get_language: unsafe extern "system" fn(*mut EnvOptions, *mut *mut u16) -> HRESULT,
    put_language: unsafe extern "system" fn(*mut EnvOptions, *const u16) -> HRESULT,
    get_target_ver: unsafe extern "system" fn(*mut EnvOptions, *mut *mut u16) -> HRESULT,
    put_target_ver: unsafe extern "system" fn(*mut EnvOptions, *const u16) -> HRESULT,
    get_sso: unsafe extern "system" fn(*mut EnvOptions, *mut BOOL) -> HRESULT,
    put_sso: unsafe extern "system" fn(*mut EnvOptions, BOOL) -> HRESULT,
}

unsafe extern "system" fn opt_qi(
    this: *mut EnvOptions,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe {
        if !iid.is_null()
            && (guid_eq(&*iid, &IID_IUNKNOWN)
                || guid_eq(&*iid, &IID_ICOREWEBVIEW2_ENVIRONMENT_OPTIONS))
        {
            (*this).refs.fetch_add(1, Ordering::Relaxed);
            *out = this.cast();
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn opt_add_ref(this: *mut EnvOptions) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn opt_release(this: *mut EnvOptions) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        unsafe { drop(Box::from_raw(this)) };
    }
    prev - 1
}

unsafe extern "system" fn opt_get_additional_args(
    _this: *mut EnvOptions,
    out: *mut *mut u16,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = alloc_com_wstr(BROWSER_ARGS) };
    S_OK
}

unsafe extern "system" fn opt_put_str(_this: *mut EnvOptions, _val: *const u16) -> HRESULT {
    S_OK
}

unsafe extern "system" fn opt_get_null_str(_this: *mut EnvOptions, out: *mut *mut u16) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    S_OK
}

unsafe extern "system" fn opt_get_target_ver(
    this: *mut EnvOptions,
    out: *mut *mut u16,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = alloc_com_wstr(&(*this).target_version) };
    S_OK
}

unsafe extern "system" fn opt_get_sso(_this: *mut EnvOptions, out: *mut BOOL) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = 0 };
    S_OK
}

unsafe extern "system" fn opt_put_sso(_this: *mut EnvOptions, _val: BOOL) -> HRESULT {
    S_OK
}

static ENV_OPTIONS_VTBL: EnvOptionsVtbl = EnvOptionsVtbl {
    qi: opt_qi,
    add_ref: opt_add_ref,
    release: opt_release,
    get_additional_args: opt_get_additional_args,
    put_additional_args: opt_put_str,
    get_language: opt_get_null_str,
    put_language: opt_put_str,
    get_target_ver: opt_get_target_ver,
    put_target_ver: opt_put_str,
    get_sso: opt_get_sso,
    put_sso: opt_put_sso,
};

impl EnvOptions {
    fn create(target_version: String) -> *mut c_void {
        Box::into_raw(Box::new(EnvOptions {
            vtable: &ENV_OPTIONS_VTBL,
            refs: AtomicU32::new(1),
            target_version,
        }))
        .cast()
    }
}

type CreateEnvInternalFn = unsafe extern "system" fn(
    check_running_instance: i32,
    runtime_type: i32,
    user_data_folder: *const u16,
    environment_options: *mut c_void,
    handler: *mut c_void,
) -> HRESULT;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Finds `EmbeddedBrowserWebView.dll` and its version folder inside the installed
/// Edge WebView2 Runtime.
fn find_webview2_dll() -> Option<(String, PathBuf)> {
    let roots = [
        PathBuf::from(r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application"),
        PathBuf::from(r"C:\Program Files\Microsoft\EdgeWebView\Application"),
    ];
    let mut best: Option<(String, PathBuf)> = None;
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            let dll = entry
                .path()
                .join("EBWebView")
                .join("x64")
                .join("EmbeddedBrowserWebView.dll");
            if dll.is_file() && best.as_ref().is_none_or(|(b, _)| name > *b) {
                best = Some((name, dll));
            }
        }
    }
    best
}

// --- Minimal COM vtable wrappers for WebView2 ---

#[inline]
unsafe fn com_slot(obj: *mut c_void, idx: usize) -> *const c_void {
    // SAFETY: `obj` is a valid COM interface pointer whose first field is its vtable*.
    let vtbl = unsafe { *(obj as *const *const *const c_void) };
    unsafe { *vtbl.add(idx) }
}

unsafe fn com_add_ref(obj: *mut c_void) {
    if !obj.is_null() {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(com_slot(obj, 1)) };
        unsafe { f(obj) };
    }
}

unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(com_slot(obj, 2)) };
        unsafe { f(obj) };
    }
}

unsafe fn com_qi(obj: *mut c_void, iid: &GUID) -> *mut c_void {
    let mut out = std::ptr::null_mut();
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(obj, 0)) };
    let hr = unsafe { f(obj, iid, &mut out) };
    if hr >= 0 { out } else { std::ptr::null_mut() }
}

/// Generic COM completion handler (`IUnknown` + `Invoke(HRESULT, *mut c_void)`).
#[repr(C)]
struct ComCallback {
    vtable: *const ComCallbackVtbl,
    refs: AtomicU32,
    iid: Option<GUID>,
    result: Option<CallbackResult>,
}

enum CallbackResult {
    Interface(mpsc::Sender<(HRESULT, *mut c_void)>),
    Text(mpsc::Sender<(HRESULT, String)>),
}

const EXECUTE_SCRIPT_IID: GUID = GUID::from_u128(0x49511172_cc67_4bca_9923_137112f4c4cc);
const ADD_SCRIPT_IID: GUID = GUID::from_u128(0xb99369f3_9b11_47b5_bc6f_8e7895fcea17);

#[repr(C)]
struct ComCallbackVtbl {
    qi: unsafe extern "system" fn(*mut ComCallback, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut ComCallback) -> u32,
    release: unsafe extern "system" fn(*mut ComCallback) -> u32,
    invoke: unsafe extern "system" fn(*mut ComCallback, HRESULT, *mut c_void) -> HRESULT,
}

unsafe extern "system" fn cb_qi(
    this: *mut ComCallback,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = std::ptr::null_mut();
        if let Some(expected) = &(*this).iid
            && (iid.is_null() || !(guid_eq(&*iid, &IID_IUNKNOWN) || guid_eq(&*iid, expected)))
        {
            return E_NOINTERFACE;
        }
        (*this).refs.fetch_add(1, Ordering::Relaxed);
        *out = this.cast();
    }
    S_OK
}

unsafe extern "system" fn cb_add_ref(this: *mut ComCallback) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn cb_release(this: *mut ComCallback) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        // SAFETY: last COM ref; reclaim the Box allocated in `ComCallback::new`.
        unsafe { drop(Box::from_raw(this)) };
    }
    prev - 1
}

unsafe extern "system" fn cb_invoke(
    this: *mut ComCallback,
    hr: HRESULT,
    result_obj: *mut c_void,
) -> HRESULT {
    unsafe {
        match (*this).result.take() {
            Some(CallbackResult::Interface(tx)) => {
                com_add_ref(result_obj);
                if tx.send((hr, result_obj)).is_err() {
                    com_release(result_obj);
                }
            }
            Some(CallbackResult::Text(tx)) => {
                let value = if result_obj.is_null() {
                    String::new()
                } else {
                    windows_core::PCWSTR(result_obj.cast()).to_string().unwrap_or_default()
                };
                let _ = tx.send((hr, value));
            }
            None => {}
        }
    }
    S_OK
}

static CB_VTBL: ComCallbackVtbl = ComCallbackVtbl {
    qi: cb_qi,
    add_ref: cb_add_ref,
    release: cb_release,
    invoke: cb_invoke,
};

impl ComCallback {
    fn create() -> (*mut c_void, mpsc::Receiver<(HRESULT, *mut c_void)>) {
        let (tx, rx) = mpsc::channel();
        (Self::allocate(None, Some(CallbackResult::Interface(tx))), rx)
    }

    fn allocate(iid: Option<GUID>, result: Option<CallbackResult>) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            vtable: &CB_VTBL,
            refs: AtomicU32::new(1),
            iid,
            result,
        })).cast()
    }
}

/// Pumps Win32 messages on this STA thread until `rx` delivers a result or times out.
fn pump_until<T>(rx: &mpsc::Receiver<T>, timeout: Duration) -> Option<T> {
    let deadline = Instant::now() + timeout;
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        if let Ok(val) = rx.try_recv() {
            return Some(val);
        }
        unsafe {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    None
}

fn is_web_url(uri: &str) -> bool {
    uri.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}
#[derive(Clone, Copy)]
enum NavigationEvent {
    Starting,
    NewWindow,
}

impl NavigationEvent {
    fn iid(self) -> GUID {
        match self {
            Self::Starting => GUID::from_u128(0x9adbe429_f36d_432b_9ddc_f8881fbd76e3),
            Self::NewWindow => GUID::from_u128(0xd4c185fe_c81c_4989_97af_2d3fa7ab5651),
        }
    }
}

#[repr(C)]
struct NavigationHandler {
    vtable: &'static NavigationHandlerVtbl,
    refs: AtomicU32,
    event: NavigationEvent,
    pending: Rc<Cell<Option<String>>>,
}

#[repr(C)]
struct NavigationHandlerVtbl {
    qi: unsafe extern "system" fn(*mut NavigationHandler, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut NavigationHandler) -> u32,
    release: unsafe extern "system" fn(*mut NavigationHandler) -> u32,
    invoke: unsafe extern "system" fn(*mut NavigationHandler, *mut c_void, *mut c_void) -> HRESULT,
}

unsafe extern "system" fn navigation_qi(
    this: *mut NavigationHandler,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = std::ptr::null_mut();
        if iid.is_null() || !(guid_eq(&*iid, &IID_IUNKNOWN) || guid_eq(&*iid, &(*this).event.iid())) {
            return E_NOINTERFACE;
        }
        navigation_add_ref(this);
        *out = this.cast();
    }
    S_OK
}

unsafe extern "system" fn navigation_add_ref(this: *mut NavigationHandler) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn navigation_release(this: *mut NavigationHandler) -> u32 {
    let previous = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
    if previous == 1 {
        unsafe { drop(Box::from_raw(this)) };
    }
    previous - 1
}

unsafe fn com_get_string(obj: *mut c_void, slot: usize) -> Option<String> {
    let get: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(obj, slot)) };
    let mut value = std::ptr::null_mut();
    if unsafe { get(obj, &mut value) } < 0 || value.is_null() {
        return None;
    }
    let text = unsafe { windows_core::PCWSTR(value).to_string() }.ok();
    unsafe { CoTaskMemFree(value.cast()) };
    text
}

unsafe extern "system" fn navigation_invoke(
    this: *mut NavigationHandler,
    _sender: *mut c_void,
    args: *mut c_void,
) -> HRESULT {
    if args.is_null() {
        return E_POINTER;
    }
    let handler = unsafe { &*this };
    // Both event args expose get_Uri in slot 3.
    let uri = unsafe { com_get_string(args, 3) };
    let is_web = uri.as_deref().is_some_and(is_web_url);

    let setter_slot = match handler.event {
        NavigationEvent::Starting if is_web => return S_OK,
        NavigationEvent::Starting => 8, // NavigationStartingEventArgs::put_Cancel
        NavigationEvent::NewWindow => {
            let get_user_initiated: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT =
                unsafe { std::mem::transmute(com_slot(args, 8)) };
            let mut user_initiated = 0;
            let hr = unsafe { get_user_initiated(args, &mut user_initiated) };
            if is_web && hr >= 0 && user_initiated != 0 {
                handler.pending.set(uri);
            }
            6 // NewWindowRequestedEventArgs::put_Handled
        }
    };
    let set: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(args, setter_slot)) };
    unsafe { set(args, 1) }
}

static NAVIGATION_HANDLER_VTBL: NavigationHandlerVtbl = NavigationHandlerVtbl {
    qi: navigation_qi,
    add_ref: navigation_add_ref,
    release: navigation_release,
    invoke: navigation_invoke,
};

pub(super) struct WebViewHandle {
    controller: *mut c_void,
    webview: *mut c_void,
    pending_navigation: Rc<Cell<Option<String>>>,
}

impl WebViewHandle {
    unsafe fn register_navigation_handler(
        &self,
        event: NavigationEvent,
    ) -> bool {
        let slot = match event {
            NavigationEvent::Starting => 7,
            NavigationEvent::NewWindow => 44,
        };
        let register: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, slot)) };
        let handler = Box::into_raw(Box::new(NavigationHandler {
            vtable: &NAVIGATION_HANDLER_VTBL,
            refs: AtomicU32::new(1),
            event,
            pending: Rc::clone(&self.pending_navigation),
        }));
        let mut token = 0;
        let hr = unsafe { register(self.webview, handler.cast(), &mut token) };
        unsafe { navigation_release(handler) };
        hr >= 0
    }

    fn viewport_zoom(&self) -> f64 {
        // ICoreWebView2Controller::get_ZoomFactor
        let get: unsafe extern "system" fn(*mut c_void, *mut f64) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.controller, 7)) };
        let mut zoom = 1.0;
        if unsafe { get(self.controller, &mut zoom) } >= 0 && zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        }
    }

    unsafe fn set_zoom(&self, zoom: f64) {
        // ICoreWebView2Controller::put_ZoomFactor
        let set: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.controller, 8)) };
        let _ = unsafe { set(self.controller, zoom) };
    }

    unsafe fn open_pending_navigation(&self) {
        if let Some(uri) = self.pending_navigation.take() {
            unsafe { self.navigate(&uri) };
        }
    }

    pub(super) unsafe fn navigate(&self, url: &str) {
        let w = wide(url);
        // ICoreWebView2::Navigate = vtable slot 5
        let f: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 5)) };
        let _ = unsafe { f(self.webview, w.as_ptr()) };
    }

    unsafe fn add_script_on_document_created(&self, js: &str) {
        let w = wide(js);
        // ICoreWebView2::AddScriptToExecuteOnDocumentCreated = vtable slot 27
        let f: unsafe extern "system" fn(*mut c_void, *const u16, *mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 27)) };
        let callback = ComCallback::allocate(Some(ADD_SCRIPT_IID), None);
        let _ = unsafe { f(self.webview, w.as_ptr(), callback) };
        unsafe { com_release(callback) };
    }

    /// Whether the page marked its title: the mouse is over something clickable.
    unsafe fn pointer_hover(&self) -> (bool, bool) {
        // ICoreWebView2::get_DocumentTitle = vtable slot 48
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 48)) };
        let mut title: *mut u16 = std::ptr::null_mut();
        if unsafe { f(self.webview, &mut title) } < 0 || title.is_null() {
            return (false, false);
        }
        // SAFETY: a NUL-terminated string the browser allocated for us.
        let (first, second) = unsafe { (*title, if *title == 0 { 0 } else { *title.add(1) }) };
        unsafe { CoTaskMemFree(title.cast()) };
        let hover = first == 0x2063;
        let shorts = first == 0x2064 || (hover && second == 0x2064);
        (hover, shorts)
    }

    pub(super) unsafe fn execute_script(&self, js: &str) {
        let _ = unsafe { self.execute_script_callback(js, None) };
    }

    unsafe fn execute_script_callback(&self, js: &str, result: Option<CallbackResult>) -> HRESULT {
        let w = wide(js);
        // ICoreWebView2::ExecuteScript = vtable slot 29
        let f: unsafe extern "system" fn(*mut c_void, *const u16, *mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 29)) };
        let callback = ComCallback::allocate(Some(EXECUTE_SCRIPT_IID), result);
        let hr = unsafe { f(self.webview, w.as_ptr(), callback) };
        unsafe { com_release(callback) };
        hr
    }

    unsafe fn call_cdp(&self, method: &str, params_json: &str) {
        let m = wide(method);
        let p = wide(params_json);
        // ICoreWebView2::CallDevToolsProtocolMethod = vtable slot 36
        let f: unsafe extern "system" fn(*mut c_void, *const u16, *const u16, *mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 36)) };
        let _ = unsafe { f(self.webview, m.as_ptr(), p.as_ptr(), std::ptr::null_mut()) };
    }

    unsafe fn can_go_back(&self) -> bool {
        // ICoreWebView2::get_CanGoBack = vtable slot 38
        let f: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 38)) };
        let mut can: BOOL = 0;
        let hr = unsafe { f(self.webview, &mut can) };
        hr >= 0 && can != 0
    }

    unsafe fn go_back(&self) {
        // ICoreWebView2::GoBack = vtable slot 40
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 40)) };
        let _ = unsafe { f(self.webview) };
    }

    unsafe fn set_user_agent(&self, user_agent: &str) {
        // ICoreWebView2::get_Settings = vtable slot 3
        let get_settings: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.webview, 3)) };
        let mut settings = std::ptr::null_mut();
        if unsafe { get_settings(self.webview, &mut settings) } >= 0 && !settings.is_null() {
            let settings2 = unsafe { com_qi(settings, &IID_ICOREWEBVIEW2_SETTINGS2) };
            if !settings2.is_null() {
                let ua = wide(user_agent);
                // ICoreWebView2Settings2::put_UserAgent = vtable slot 22
                let put_ua: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT =
                    unsafe { std::mem::transmute(com_slot(settings2, 22)) };
                let _ = unsafe { put_ua(settings2, ua.as_ptr()) };
                unsafe { com_release(settings2) };
            }
            unsafe { com_release(settings) };
        }
    }

    #[cfg(test)]
    unsafe fn close(self) {
        drop(self);
    }
}

impl Drop for WebViewHandle {
    fn drop(&mut self) {
        // ICoreWebView2Controller::Close = vtable slot 24
        let close_fn: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(com_slot(self.controller, 24)) };
        let _ = unsafe { close_fn(self.controller) };
        unsafe {
            com_release(self.webview);
            com_release(self.controller);
        }
    }
}

pub(super) struct CaptureSurface {
    dc: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl CaptureSurface {
    pub(super) fn new(width: i32, height: i32) -> Option<Self> {
        // SAFETY: standard GDI offscreen top-down 32bpp DIBSection creation.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // negative height = top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(
                dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            SelectObject(dc, bmp);
            Some(Self {
                dc,
                bmp,
                bits: bits.cast::<u8>(),
                width,
                height,
            })
        }
    }

    fn capture(&self, hwnd: HWND) -> bool {
        self.capture_to(hwnd, phone_screen::submit_frame)
    }

    /// Captures `hwnd` and hands its pixels (top-down BGRA) to `sink`.
    pub(super) fn capture_to(&self, hwnd: HWND, sink: fn(u32, u32, &[u8])) -> bool {
        // SAFETY: `self.dc` holds our `VIEW_W x VIEW_H` DIBSection; `hwnd` is alive.
        let ok = unsafe { PrintWindow(hwnd, self.dc, PW_RENDERFULLCONTENT) };
        if ok != 0 {
            let len = (self.width as usize) * (self.height as usize) * 4;
            // SAFETY: `self.bits` points to `len` bytes of top-down BGRA pixels.
            let slice = unsafe { std::slice::from_raw_parts(self.bits, len) };
            sink(self.width as u32, self.height as u32, slice);
            true
        } else {
            false
        }
    }
}

impl Drop for CaptureSurface {
    fn drop(&mut self) {
        // SAFETY: releasing GDI handles owned by this struct.
        unsafe {
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

unsafe extern "system" fn host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_host_window() -> Option<HWND> {
    create_host_window_sized(VIEW_W, VIEW_H)
}

pub(super) fn create_host_window_sized(width: i32, height: i32) -> Option<HWND> {
    let class_name = wide("VictoryPhoneBingHost");
    let title = wide("VictoryPhoneBing");
    // SAFETY: creating an invisible (alpha=1), click-through, non-activating
    // popup window so Chromium's compositor stays active without stealing focus.
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(host_wndproc),
            hInstance: hinst,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            width,
            height,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return None;
        }
        // Alpha = 1/255: invisible to user, yet visible to DWM so PrintWindow
        // captures crisp full-opacity WebView2 frames at 30+ FPS!
        SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
        Some(hwnd)
    }
}

unsafe fn init_phone_webview(hwnd: HWND, app: PhoneApp) -> Option<WebViewHandle> {
    let url = home_url(app)?;
    let view = unsafe {
        init_webview2_with(hwnd, "", VIEW_W, VIEW_H, &[HOVER_SCRIPT], BrowserLayout::PhoneMobile)
    }?;
    if !unsafe { view.register_navigation_handler(NavigationEvent::Starting) }
        || !unsafe { view.register_navigation_handler(NavigationEvent::NewWindow) }
    {
        tracing::warn!("could not register Bing web navigation handlers");
        return None;
    }
    if app == PhoneApp::Nhk {
        unsafe { view.add_script_on_document_created(include_str!("nhk.js")) };
    }
    unsafe { view.navigate(url) };
    Some(view)
}

pub(super) enum BrowserLayout {
    PhoneMobile,
    TvDesktop,
}

/// A WebView2 of `width` x `height` in `hwnd`, showing `start_url`, with
/// The selected layout controls the user agent and volume behavior.
pub(super) unsafe fn init_webview2_with(
    hwnd: HWND,
    start_url: &str,
    width: i32,
    height: i32,
    scripts: &[&str],
    layout: BrowserLayout,
) -> Option<WebViewHandle> {
    let (runtime_ver, dll_path) = find_webview2_dll()?;
    tracing::info!(version = %runtime_ver, path = %dll_path.display(), "phone-yt: loading Edge WebView2 runtime");
    let dll_w = wide(&dll_path.to_string_lossy());
    let hmod = unsafe { LoadLibraryW(dll_w.as_ptr()) };
    if hmod.is_null() {
        tracing::warn!("phone-yt: LoadLibraryW failed for EmbeddedBrowserWebView.dll");
        return None;
    }
    let proc = unsafe {
        GetProcAddress(
            hmod,
            c"CreateWebViewEnvironmentWithOptionsInternal".as_ptr().cast(),
        )
    }?;
    let create_env: CreateEnvInternalFn = unsafe { std::mem::transmute(proc) };

    let profile_dir = if cfg!(test) {
        "larp-phone-bing-profile-test"
    } else if cfg!(feature = "phone") {
        "larp-phone-bing-profile"
    } else {
        "larp-tv-profile"
    };
    // Portable: in larp's folder (`cache\`), never %LOCALAPPDATA%.
    let user_data = crate::home().join("cache").join(profile_dir);
    let _ = std::fs::create_dir_all(&user_data);
    let user_data_w = wide(&user_data.to_string_lossy());

    let (env_cb, env_rx) = ComCallback::create();
    let env_opts = EnvOptions::create(runtime_ver);
    let hr = unsafe {
        create_env(
            1, // checkRunningInstance = TRUE
            0, // Evergreen WebView2 Runtime
            user_data_w.as_ptr(),
            env_opts,
            env_cb,
        )
    };
    unsafe { com_release(env_opts) };
    unsafe { com_release(env_cb) };
    if hr < 0 {
        phone_screen::diag_log(&format!("CreateWebViewEnvironment failed: hr={hr:#x}"));
        tracing::warn!(hr = format_args!("{hr:#x}"), "phone-yt: CreateWebViewEnvironment failed");
        return None;
    }
    let (env_hr, env_ptr) = pump_until(&env_rx, Duration::from_secs(15))?;
    if env_hr < 0 || env_ptr.is_null() {
        phone_screen::diag_log(&format!("WebView2 env callback failed: hr={env_hr:#x}"));
        tracing::warn!(
            hr = format_args!("{env_hr:#x}"),
            "phone-yt: WebView2 environment callback failed"
        );
        return None;
    }

    // ICoreWebView2Environment::CreateCoreWebView2Controller = vtable slot 3
    let create_ctrl: unsafe extern "system" fn(*mut c_void, HWND, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(env_ptr, 3)) };
    let (ctrl_cb, ctrl_rx) = ComCallback::create();
    let hr = unsafe { create_ctrl(env_ptr, hwnd, ctrl_cb) };
    unsafe { com_release(ctrl_cb) };
    unsafe { com_release(env_ptr) };
    if hr < 0 {
        tracing::warn!(hr = format_args!("{hr:#x}"), "phone-yt: CreateCoreWebView2Controller failed");
        return None;
    }
    let (ctrl_hr, ctrl_ptr) = pump_until(&ctrl_rx, Duration::from_secs(15))?;
    if ctrl_hr < 0 || ctrl_ptr.is_null() {
        tracing::warn!(
            hr = format_args!("{ctrl_hr:#x}"),
            "phone-yt: WebView2 controller callback failed"
        );
        return None;
    }

    // Set controller bounds & visibility.
    // Note: on Windows x64 ABI, 16-byte `RECT` by value is passed by pointer in RDX.
    let bounds = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // ICoreWebView2Controller::put_Bounds = vtable slot 6
    let put_bounds: unsafe extern "system" fn(*mut c_void, *const RECT) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(ctrl_ptr, 6)) };
    let _ = unsafe { put_bounds(ctrl_ptr, &bounds) };

    // ICoreWebView2Controller::put_IsVisible = vtable slot 4
    let put_visible: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(ctrl_ptr, 4)) };
    let _ = unsafe { put_visible(ctrl_ptr, 1) };

    // ICoreWebView2Controller::get_CoreWebView2 = vtable slot 25
    let get_wv: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(com_slot(ctrl_ptr, 25)) };
    let mut wv_ptr = std::ptr::null_mut();
    let hr = unsafe { get_wv(ctrl_ptr, &mut wv_ptr) };
    if hr < 0 || wv_ptr.is_null() {
        tracing::warn!(hr = format_args!("{hr:#x}"), "phone-yt: get_CoreWebView2 failed");
        unsafe { com_release(ctrl_ptr) };
        return None;
    }

    let handle = WebViewHandle {
        controller: ctrl_ptr,
        webview: wv_ptr,
        pending_navigation: Rc::new(Cell::new(None)),
    };
    unsafe {
        match layout {
            BrowserLayout::PhoneMobile => {
                handle.set_user_agent(MOBILE_USER_AGENT);
                handle.call_cdp(
                    "Emulation.setUserAgentOverride",
                    &format!(
                        r#"{{"userAgent":"{MOBILE_USER_AGENT}","platform":"Linux armv8l","userAgentMetadata":{{"brands":[{{"brand":"Chromium","version":"126"}},{{"brand":"Google Chrome","version":"126"}}],"platform":"Android","platformVersion":"14.0.0","architecture":"","model":"Pixel 8","mobile":true}}}}"#
                    ),
                );
                handle.call_cdp(
                    "Emulation.setDeviceMetricsOverride",
                    &format!(
                        r#"{{"width":{width},"height":{height},"screenWidth":{width},"screenHeight":{height},"deviceScaleFactor":1,"mobile":true}}"#
                    ),
                );
            }
            BrowserLayout::TvDesktop => {
                handle.add_script_on_document_created("window.__larpNoCap = true;");
            }
        }
        handle.add_script_on_document_created(ANTI_PAUSE_SCRIPT);
        for script in scripts {
            handle.add_script_on_document_created(script);
        }
        handle.call_cdp("Emulation.setFocusEmulationEnabled", r#"{"enabled":true}"#);
        handle.call_cdp("Page.setWebLifecycleState", r#"{"state":"active"}"#);
        if !start_url.is_empty() {
            handle.navigate(start_url);
        }
    }
    tracing::info!(url = start_url, "phone-yt: Edge WebView2 ready!");
    Some(handle)
}

fn dispatch_input(wv: &WebViewHandle, ev: PhoneInput, left_held: &mut bool) {
    let to_px = |nx: f32, ny: f32| -> (f64, f64) {
        // CDP expects CSS pixels. The phone cursor is normalized to the
        // captured surface, which is measured before browser page zoom.
        let zoom = wv.viewport_zoom();
        (
            f64::from(nx.clamp(0.0, 1.0)) * f64::from(VIEW_W - 1) / zoom,
            f64::from(ny.clamp(0.0, 1.0)) * f64::from(VIEW_H - 1) / zoom,
        )
    };
    unsafe {
        match ev {
            PhoneInput::MouseMove { nx, ny } => {
                let (x, y) = to_px(nx, ny);
                let buttons = if *left_held { 1 } else { 0 };
                let json = format!(r#"{{"type":"mouseMoved","x":{x},"y":{y},"buttons":{buttons}}}"#);
                wv.call_cdp("Input.dispatchMouseEvent", &json);
            }
            PhoneInput::MouseButton {
                nx,
                ny,
                down,
                right,
            } => {
                if !right {
                    *left_held = down;
                }
                let (x, y) = to_px(nx, ny);
                let ty = if down { "mousePressed" } else { "mouseReleased" };
                let btn = if right { "right" } else { "left" };
                let buttons = if down { if right { 2 } else { 1 } } else { 0 };
                let json = format!(
                    r#"{{"type":"{ty}","x":{x},"y":{y},"button":"{btn}","buttons":{buttons},"clickCount":1}}"#
                );
                wv.call_cdp("Input.dispatchMouseEvent", &json);
            }
            PhoneInput::PadClick(down) => {
                *left_held = down;
                let (nx, ny, _) = phone_screen::cursor_norm();
                let (x, y) = to_px(nx, crate::controls::content_y(ny));
                let ty = if down { "mousePressed" } else { "mouseReleased" };
                let buttons = if down { 1 } else { 0 };
                let json = format!(
                    r#"{{"type":"{ty}","x":{x},"y":{y},"button":"left","buttons":{buttons},"clickCount":1}}"#
                );
                wv.call_cdp("Input.dispatchMouseEvent", &json);
            }
            PhoneInput::MouseWheel { delta_y } | PhoneInput::PadScroll(delta_y) => {
                let (nx, ny, _) = phone_screen::cursor_norm();
                let (x, y) = to_px(nx, crate::controls::content_y(ny));
                // CDP deltaY > 0 scrolls down; Win32 wheel delta > 0 scrolls up.
                let dy = -delta_y;
                let json = format!(
                    r#"{{"type":"mouseWheel","x":{x},"y":{y},"deltaX":0,"deltaY":{dy}}}"#
                );
                wv.call_cdp("Input.dispatchMouseEvent", &json);
            }

            PhoneInput::Key { vk, down } => {
                let ty = if down { "rawKeyDown" } else { "keyUp" };
                let key_name = match vk {
                    0x08 => "Backspace",
                    0x09 => "Tab",
                    0x0D => "Enter",
                    0x20 => " ",
                    0x25 => "ArrowLeft",
                    0x26 => "ArrowUp",
                    0x27 => "ArrowRight",
                    0x28 => "ArrowDown",
                    _ => "",
                };
                let json = if vk == 8 && down {
                    r#"{"type":"rawKeyDown","key":"Backspace","code":"Backspace","windowsVirtualKeyCode":8,"commands":["DeleteBackward"]}"#.to_string()
                } else if vk == 13 && down {
                    r#"{"type":"keyDown","key":"Enter","code":"Enter","windowsVirtualKeyCode":13,"text":"\r","unmodifiedText":"\r"}"#.to_string()
                } else if !key_name.is_empty() {
                    format!(
                        r#"{{"type":"{ty}","windowsVirtualKeyCode":{vk},"key":"{key_name}"}}"#
                    )
                } else {
                    format!(r#"{{"type":"{ty}","windowsVirtualKeyCode":{vk}}}"#)
                };
                wv.call_cdp("Input.dispatchKeyEvent", &json);
            }
            PhoneInput::Char(ch) => {
                let mut utf16 = [0u16; 2];
                let escaped = ch.encode_utf16(&mut utf16).iter()
                    .map(|unit| format!("\\u{unit:04x}"))
                    .collect::<String>();
                let json = format!(r#"{{"text":"{escaped}"}}"#);
                wv.call_cdp("Input.insertText", &json);
            }
            PhoneInput::PadBack | PhoneInput::HistoryBack => {
                if wv.can_go_back() {
                    wv.go_back();
                } else if matches!(ev, PhoneInput::PadBack) {
                    phone_screen::set_browser_open(false);
                }
            }
            PhoneInput::PadSearch => {
                wv.execute_script(
                    r#"(function(){
                        const search = document.querySelector('#sb_form_q, input[name="q"], textarea[name="q"], input[type="search"]');
                        if (search) { search.focus(); search.click(); }
                    })();"#,
                );
            }
            PhoneInput::Short(d) => {
                wv.execute_script(&format!("window.__larpShort && window.__larpShort({d});"));
            }
            PhoneInput::PadPlayPause => {
                wv.execute_script(
                    r#"(function(){
                        const vids = Array.from(document.querySelectorAll('video'));
                        const cy = window.innerHeight * 0.5;
                        vids.sort((a, b) => {
                            const ra = a.getBoundingClientRect(), rb = b.getBoundingClientRect();
                            return Math.abs((ra.top + ra.bottom) * 0.5 - cy) - Math.abs((rb.top + rb.bottom) * 0.5 - cy);
                        });
                        const v = vids[0];
                        if (v) {
                            if (v.paused) { v.play(); } else { v.pause(); }
                        }
                    })();"#,
                );
            }
        }
    }
}

static STARTED: AtomicBool = AtomicBool::new(false);

/// Spawns the dedicated STA background thread hosting Edge WebView2.
pub(super) fn start_background_thread() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("larp-phone-bing".into())
        .spawn(run_thread);
}

fn run_thread() {
    // SAFETY: STA COM initialization dedicated to this WebView2 UI thread.
    let com_hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if com_hr < 0 {
        tracing::warn!(hr = format_args!("{com_hr:#x}"), "phone-yt: CoInitializeEx failed");
        return;
    }

    let Some(hwnd) = create_host_window() else {
        tracing::warn!("phone-bing: failed to create the offscreen WebView2 host");
        unsafe { CoUninitialize() };
        return;
    };
    let Some(surface) = CaptureSurface::new(VIEW_W, VIEW_H) else {
        tracing::warn!("phone-bing: failed to create DIBSection capture surface");
        unsafe {
            DestroyWindow(hwnd);
            CoUninitialize();
        }
        return;
    };

    // Keep the view and its history alive after the phone app closes.
    let mut view: Option<WebViewHandle> = None;
    let mut loaded = PhoneApp::None;
    let mut android: Option<super::android::Session> = None;
    let mut android_app = PhoneApp::None;
    let mut was_open = false;
    let mut left_held = false;
    let mut f7_was_down = false;
    let mut esc_was_down = false;
    let mut dumped_diag_on_f7 = false;
    let mut last_capture = Instant::now();
    let mut last_phone_poll = Instant::now();
    let mut msg = MSG::default();

    phone_screen::diag_log("Bing webview background thread running");

    let is_our_foreground = || -> bool {
        let mut pid = 0u32;
        // SAFETY: plain foreground window query.
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return false;
        }
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        pid == std::process::id()
    };

    loop {
        unsafe {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Reliable F7 & Esc polling (works even when the title window isn't
        // subclassed or raw input bypasses WM_KEYDOWN).
        let fg = is_our_foreground();
        let f7_down = fg && (unsafe { GetAsyncKeyState(crate::toggle_key()) } < 0);
        if f7_down && !f7_was_down {
            phone_screen::toggle_browser("async_poll");
            if !dumped_diag_on_f7 {
                dumped_diag_on_f7 = true;
                super::hooks::dump_diagnostics("f7_pressed");
            }
        }
        f7_was_down = f7_down;

        let esc_down = fg && (unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE)) } < 0);
        if esc_down && !esc_was_down && phone_screen::is_browser_open() && !crate::input::has_game_window() {
            phone_screen::diag_log("Esc pressed (async_poll) -> closing phone web app");
            phone_screen::open_app(PhoneApp::None);
        }
        esc_was_down = esc_down;

        // Poll `fwuiAppManager` every 100ms so putting the phone away closes active app.
        if last_phone_poll.elapsed() >= Duration::from_millis(100) {
            last_phone_poll = Instant::now();
            let phone_up = super::hooks::poll_phone_open();
            phone_screen::set_phone_open(phone_up);
        }

        let app = phone_screen::active_app();
        let open = app != PhoneApp::None;
        if app != android_app {
            android.take();
            android_app = PhoneApp::None;
        }
        if matches!(app, PhoneApp::Music | PhoneApp::Android) {
            if android_app != app {
                android_app = app;
                left_held = false;
                let _ = phone_screen::take_inputs();
                android = super::android::Session::start(app == PhoneApp::Android);
                if android.is_some() {
                    drop(view.take());
                    was_open = false;
                    loaded = PhoneApp::None;
                    phone_screen::set_cursor_pointer(false);
                }
            }
            if let Some(session) = &mut android {
                if session.pump() {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                android = None;
                phone_screen::diag_log("Android connection ended");
            }
            if app == PhoneApp::Android {
                phone_screen::diag_log("Android desktop unavailable. Check phone-android.txt and emulator.log");
                if phone_screen::active_app() == app { phone_screen::open_app(PhoneApp::None); }
                continue;
            }
        }
        if open && loaded != app {
            // Only one WebView at once. Reset history, keyboard focus and media on app changes.
            drop(view.take());
            left_held = false;
            was_open = false;
            let _ = phone_screen::take_inputs();
            view = unsafe { init_phone_webview(hwnd, app) };
            if view.is_none() {
                phone_screen::diag_log(&format!("{app:?} WebView2 initialization failed; releasing input"));
                if phone_screen::active_app() == app { phone_screen::open_app(PhoneApp::None); }
                loaded = PhoneApp::None;
                continue;
            }
            loaded = app;
            phone_screen::diag_log(&format!("{app:?} WebView2 initialized"));
            if phone_screen::active_app() != app {
                drop(view.take());
                loaded = PhoneApp::None;
                continue;
            }
        }
        if was_open != open {
            left_held = false;
            if let Some(handle) = view.as_ref() {
                unsafe {
                    if open {
                        handle.call_cdp("Emulation.setFocusEmulationEnabled", r#"{"enabled":true}"#);
                        handle.call_cdp("Page.setWebLifecycleState", r#"{"state":"active"}"#);
                        handle.execute_script("window.__ytAppClosed = false;");
                    } else {
                        handle.execute_script(
                            "window.__ytAppClosed = true; document.querySelectorAll('video,audio').forEach(v => v.pause());",
                        );
                    }
                }
                if open {
                    surface.capture(hwnd);
                    last_capture = Instant::now();
                }
            }
            // Stop any detached audio elements after closing the music app.
            if !open && loaded == PhoneApp::Music {
                drop(view.take());
                loaded = PhoneApp::None;
            }
            was_open = open;
        }

        if let Some(handle) = view.as_ref().filter(|_| open) {
            unsafe { handle.open_pending_navigation() };
            for ev in phone_screen::take_inputs() {
                dispatch_input(handle, ev, &mut left_held);
            }
            if last_capture.elapsed() >= Duration::from_millis(33) {
                last_capture = Instant::now();
                let (hover, _) = unsafe { handle.pointer_hover() };
                phone_screen::set_cursor_pointer(hover);
                surface.capture(hwnd);
            }
            std::thread::sleep(Duration::from_millis(8));
        } else {
            // Drain stale input events while closed.
            let _ = phone_screen::take_inputs();
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump_for(duration: Duration) {
        let (_tx, rx) = mpsc::channel::<()>();
        let _ = pump_until(&rx, duration);
    }

    unsafe fn evaluate(wv: &WebViewHandle, js: &str) -> String {
        let (tx, rx) = mpsc::channel();
        let hr = unsafe { wv.execute_script_callback(js, Some(CallbackResult::Text(tx))) };
        assert!(hr >= 0, "could not execute test script {hr:#x}");
        let (hr, value) = pump_until(&rx, Duration::from_secs(4)).expect("script result");
        assert!(hr >= 0, "test script failed {hr:#x}");
        value
    }

    #[test]
    fn web_popups_are_identified_by_scheme() {
        assert!(is_web_url(BING_URL));
        assert!(is_web_url("https://example.com/"));
        assert!(is_web_url("https://play.google.com/store/apps"));
        assert!(!is_web_url("about:blank"));
        assert!(!is_web_url("market://store"));
    }
    #[test]
    #[ignore = "launches real Edge WebView2 to verify Bing in the phone browser"]
    fn webview2_live_bing_home() {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            assert!(hr >= 0, "CoInitializeEx failed: {hr:#x}");
            let hwnd = create_host_window().expect("host window");
            let wv = init_phone_webview(hwnd, PhoneApp::Bing).expect("phone browser");
            let deadline = Instant::now() + Duration::from_secs(35);
            let mut msg = MSG::default();
            let mut page = None;
            while Instant::now() < deadline {
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let source = com_get_string(wv.webview, 4).unwrap_or_default();
                let title = com_get_string(wv.webview, 48).unwrap_or_default();
                if (source.starts_with("https://cn.bing.com/")
                    || source.starts_with("https://www.bing.com/"))
                    && (title.to_ascii_lowercase().contains("bing") || title.contains("必应"))
                {
                    page = Some((source, title));
                    break;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            let (source, title) = page.expect("Bing search homepage did not load");
            eprintln!("Bing page: {source}, title: {title}");
            assert_eq!(evaluate(&wv, "navigator.userAgent.includes('Android') && navigator.userAgentData?.mobile === true"), "true");
            assert_eq!(evaluate(&wv, "visualViewport.width <= 433 && visualViewport.width >= 400"), "true");

            let selector = "#sb_form_q, input[name=q], textarea[name=q], input[type=search]";
            let ready = format!("!!document.querySelector('{selector}')");
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline && evaluate(&wv, &ready) != "true" {
                pump_for(Duration::from_millis(150));
            }
            assert_eq!(evaluate(&wv, &ready), "true", "Bing search field was not found");
            let mut left_held = false;
            let target = evaluate(&wv, &format!(
                r#"(() => {{ const r = document.querySelector('{selector}').getBoundingClientRect();
                    return [(r.x + r.width / 2) / visualViewport.width, (r.y + r.height / 2) / visualViewport.height].join('|');
                }})()"#
            ));
            let (x, y) = target.trim_matches('"').split_once('|').expect("Bing search coordinates");
            let nx = x.parse::<f32>().expect("Bing search x");
            let ny = y.parse::<f32>().expect("Bing search y");
            assert!((0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny));
            for down in [true, false] {
                dispatch_input(&wv, PhoneInput::MouseButton {
                    nx, ny, down, right: false,
                }, &mut left_held);
            }
            pump_for(Duration::from_millis(400));
            let focused = format!("document.activeElement?.matches('{selector}') ?? false");
            assert_eq!(evaluate(&wv, &focused), "true", "Bing search field was not focused after clicking it");
            for ch in ['\u{4e2d}', '\u{6587}', '\u{1f642}'] {
                dispatch_input(&wv, PhoneInput::Char(ch), &mut left_held);
            }
            pump_for(Duration::from_millis(250));
            assert_eq!(evaluate(&wv, r#"document.activeElement.value.endsWith('\u4e2d\u6587\u{1f642}')"#), "true");

            // Exercise the same soft buttons as the phone. Keep submission local.
            assert_eq!(evaluate(&wv, r#"(() => {
                const f=document.createElement('form'), q=document.createElement('input');
                window.__lpCount=0;window.__lpInput=q;f.onsubmit=e=>{e.preventDefault();window.__lpCount++;window.__lpSubmit=q.value;};
                f.append(q);document.body.prepend(f);q.focus();q.value='abc';q.setSelectionRange(2,2);
                return document.activeElement===q;
            })()"#), "true");
            for nx in [0.5,0.85] {
                for down in [true,false] {
                    crate::controls::route(PhoneInput::MouseButton{nx,ny:0.96,down,right:false},
                        |e| dispatch_input(&wv,e,&mut left_held));
                }
                pump_for(Duration::from_millis(220));
            }
            eprintln!("Test form status {}",evaluate(&wv, "[document.activeElement===window.__lpInput,window.__lpInput.value==='ac',window.__lpInput.value.length,window.__lpCount]"));
            assert_eq!(evaluate(&wv, "window.__lpInput.value==='ac'"), "true", "Backspace at cursor");
            assert_eq!(evaluate(&wv, "window.__lpSubmit==='ac' && window.__lpCount===1"), "true", "Enter submits once");
            assert_eq!(evaluate(&wv, "history.pushState(null, '', '#phone-history-test'); location.hash === '#phone-history-test'"), "true");
            dispatch_input(&wv, PhoneInput::HistoryBack, &mut left_held);
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && evaluate(&wv, "location.hash === '#phone-history-test'") == "true" {
                pump_for(Duration::from_millis(50));
            }
            assert_eq!(evaluate(&wv, "location.hash === '#phone-history-test'"), "false");


            wv.close();
            DestroyWindow(hwnd);
            CoUninitialize();
        }
    }

    #[test]
    #[ignore = "live check of two public sites with an isolated WebView2 test profile"]
    fn live_music_nhk() {
        unsafe {
            assert!(CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0);
            let hwnd = create_host_window().expect("test host");
            for app in [PhoneApp::Nhk, PhoneApp::Music] {
                let wv = init_phone_webview(hwnd, app).expect("app WebView2");
                let check = match app {
                    PhoneApp::Music => r#"location.hostname.endsWith('.music.163.com') && document.body?.innerText.includes('热歌榜') && document.body.innerText.includes('搜索') && document.querySelectorAll("a[href*='playlist']").length > 0"#,
                    PhoneApp::Nhk => r#"location.hostname === 'news.web.nhk' && document.querySelectorAll("a[href*='/newsweb/na/']").length >= 3 && !document.querySelector('#lp-news') && document.body.innerText.length > 45"#,
                    _ => unreachable!(),
                };
                let start = Instant::now();
                let mut last = String::new();
                let mut ok = false;
                while start.elapsed() < Duration::from_secs(100) {
                    pump_for(Duration::from_millis(600));
                    let url = com_get_string(wv.webview,4).unwrap_or_default();
                    if !url.starts_with("https://") { continue; }
                    if evaluate(&wv,check) == "true" { ok = true; break; }
                    let state = evaluate(&wv, "[document.title,document.readyState,document.getElementById('lp-news')?.shadowRoot.querySelector('div>div')?.textContent]");
                    if last != state { eprintln!("{app:?} {state}"); last = state; }
                }
                assert!(ok,"{app:?} timed out {last}");
                eprintln!("{app:?} after {:?} {:?}",start.elapsed(),evaluate(&wv,"[document.title,visualViewport.width,(document.getElementById('lp-news')?.shadowRoot.textContent || document.body.innerText).slice(0,150)]"));
                assert_eq!(evaluate(&wv,"visualViewport.width >= 400 && visualViewport.width <= 433"),"true");
                if app == PhoneApp::Music {
                    let locate = r#"(() => {const t=[...document.querySelectorAll('body *')].find(e=>e.textContent.trim()==='搜索'&&e.offsetWidth); if(!t)return '';const r=t.getBoundingClientRect();return [(r.left+r.width/2)/432,(r.top+r.height/2)/768].join('|')})()"#;
                    let until = Instant::now()+Duration::from_secs(35);
                    while evaluate(&wv, "document.readyState") != "\"complete\"" && Instant::now() < until {
                        pump_for(Duration::from_millis(400));
                    }
                    pump_for(Duration::from_millis(900));
                    let pos = evaluate(&wv,locate);
                    eprintln!("Search tab {pos}, {:?}",evaluate(&wv,"[document.readyState,document.querySelector('nav')?.innerText]"));
                    let (x,y) = pos.trim_matches('"').split_once('|').expect("search tab");
                    let mut held=false;
                    for down in [true,false] {
                        dispatch_input(&wv,PhoneInput::MouseButton{nx:x.parse().unwrap(),ny:y.parse().unwrap(),down,right:false},&mut held);
                        pump_for(Duration::from_millis(100));
                    }
                    let until = Instant::now()+Duration::from_secs(14);
                    while evaluate(&wv,"Array.from(document.querySelectorAll('input')).some(e=>e.offsetWidth>50)")!="true" && Instant::now()<until {pump_for(Duration::from_millis(400));}
                    eprintln!("Music search: {}",evaluate(&wv,"document.body.innerText.slice(0,85)"));
                    assert_eq!(evaluate(&wv,"Array.from(document.querySelectorAll('input')).some(e=>e.offsetWidth>50)"),"true");
                }
                wv.close();
                pump_for(Duration::from_millis(280));
            }
            DestroyWindow(hwnd);
            CoUninitialize();
        }
    }
}
