//! Optional local Android 11 backend for the Android and optional NetEase Music tiles.
//! Direct child processes only. No HTTP bridge and no APK-supplied command lines.
use crate::phone_screen::{self as phone, PhoneApp, PhoneInput};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

// Serialize full sessions, including shutdown, so a tile switch cannot race an old worker.
static DEVICE: Mutex<()> = Mutex::new(());
const SERIAL: &str = "emulator-5576";
const PACKAGE: &str = "com.netease.cloudmusic";
const NO_WINDOW: u32 = 0x08000000;
#[path = "stream.rs"]
mod stream;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    memory: u32,
    width: u32,
}
impl Settings {
    fn read(text: &str) -> Self {
        let mut cfg = Self {
            memory: 2048,
            width: 432,
        };
        for l in text.trim_start_matches('\u{feff}').lines() {
            if let Some((key, value)) = l.split_once('=') {
                match (key.trim(), value.trim().parse::<u32>()) {
                    ("memory_mb", Ok(v @ (2048 | 2560 | 3072 | 4096))) => cfg.memory = v,
                    ("stream_width", Ok(v @ (288 | 360 | 432))) => cfg.width = v,
                    _ => {}
                }
            }
        }
        cfg
    }
    fn load(home: &Path) -> Self {
        Self::read(
            &std::fs::read_to_string(home.join("mods/LarpPhone-Android/phone.ini"))
                .unwrap_or_default(),
        )
    }
}
fn sdk_path(home: &Path) -> Option<PathBuf> {
    let embedded = home.join("mods/LarpPhone-Android/Runtime");
    if embedded.join("avd/LarpPhone11.ini").is_file() {
        // Use the physical path for emulator children and their disk images.
        let p = std::fs::canonicalize(&embedded).ok()?;
        if let Some(x) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            let plain = PathBuf::from(x);
            if plain.is_absolute() {
                return Some(plain);
            }
        }
        return Some(p);
    }
    let config = std::fs::read_to_string(home.join("phone-android.txt")).ok()?;
    Some(PathBuf::from(config.trim().trim_start_matches('\u{feff}')))
}
const MAX_FRAME: usize = 4 * 1280 * 1280 + 16;

pub(super) struct Session {
    tx: mpsc::SyncSender<PhoneInput>,
    active: Arc<AtomicBool>,
    ready: mpsc::Receiver<Frame>,
    first: bool,
    last_scroll: Option<Instant>,
}
struct Frame {
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}
fn parse_frame(mut raw: Vec<u8>) -> Option<Frame> {
    if raw.len() < 12 {
        return None;
    }
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
    let (w, h, fmt) = (word(0), word(4), word(8));
    if w == 0 || h == 0 || w > 1280 || h > 1280 || !matches!(fmt, 1 | 2 | 5) {
        return None;
    }
    let size = (w * h * 4) as usize;
    let offset = raw.len().checked_sub(size)?;
    if !matches!(offset, 12 | 16) {
        return None;
    }
    raw.copy_within(offset.., 0);
    raw.truncate(size);
    for p in raw.chunks_exact_mut(4) {
        if fmt != 5 {
            p.swap(0, 2)
        }
        p[3] = 255;
    }
    Some(Frame { w, h, pixels: raw })
}
fn adb_command(root: &Path) -> Command {
    let mut cmd = Command::new(root.join("platform-tools/adb.exe"));
    cmd.current_dir(root.join("platform-tools"))
        .env("ANDROID_ADB_SERVER_PORT", "5041")
        .env("ADB_SERVER_SOCKET", "tcp:127.0.0.1:5041")
        .env("ANDROID_USER_HOME", root.join("device"))
        .env("TEMP", root.join("temp"))
        .env("TMP", root.join("temp"))
        .args(["-P", "5041", "-s", SERIAL])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}
fn adb(root: &Path, args: &[&str], limit: u64) -> Option<Vec<u8>> {
    let mut child = adb_command(root).args(args).spawn().ok()?;
    let pipe = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.take(MAX_FRAME as u64 + 1).read_to_end(&mut buf).ok()?;
        (buf.len() <= MAX_FRAME).then_some(buf)
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return reader.join().ok()?,
            Ok(Some(_)) => return None,
            Ok(None) if started.elapsed() < Duration::from_secs(limit) => {
                thread::sleep(Duration::from_millis(12))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
fn ours(root: &Path) -> bool {
    adb(root, &["emu", "avd", "name"], 4).is_some_and(|s| {
        String::from_utf8_lossy(&s).lines().next().map(str::trim) == Some("LarpPhone11")
    })
}
fn launch(root: &Path, memory: u32) -> Option<Child> {
    let log = std::fs::File::create(root.join("emulator.log")).ok()?;
    Command::new(root.join("emulator/emulator.exe"))
        .current_dir(root)
        .env("ANDROID_HOME", root)
        .env(
            "PATH",
            std::env::join_paths(std::iter::once(root.join("platform-tools")).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .ok()?,
        )
        .env("ANDROID_SDK_ROOT", root)
        .env("ANDROID_AVD_HOME", root.join("avd"))
        .env("ANDROID_ADB_SERVER_PORT", "5041")
        .env("ADB_SERVER_SOCKET", "tcp:127.0.0.1:5041")
        .env("ANDROID_USER_HOME", root.join("device"))
        .env("TEMP", root.join("temp"))
        .env("TMP", root.join("temp"))
        .arg("-adb-path")
        .arg(root.join("platform-tools/adb.exe"))
        .args([
            "-avd",
            "LarpPhone11",
            "-port",
            "5576",
            "-no-window",
            "-no-snapshot",
            "-no-boot-anim",
            "-gpu",
            "swiftshader_indirect",
            "-accel",
            "auto",
            "-cores",
            "2",
            "-memory",
            &memory.to_string(),
        ])
        .stdin(Stdio::null())
        .stderr(log.try_clone().ok()?)
        .stdout(log)
        .creation_flags(NO_WINDOW)
        .spawn()
        .ok()
}
fn point(nx: f32, ny: f32, w: u32, h: u32) -> (u32, u32) {
    (
        (nx.clamp(0., 1.) * (w - 1) as f32).round() as u32,
        (ny.clamp(0., 1.) * (h - 1) as f32).round() as u32,
    )
}
#[derive(Default)]
struct Touch {
    start: Option<(u32, u32)>,
}
impl Touch {
    fn action(&mut self, ev: PhoneInput, w: u32, h: u32) -> Option<String> {
        match ev {
            PhoneInput::PadClick(down) => {
                let (nx, ny, _) = phone::cursor_norm();
                self.action(
                    PhoneInput::MouseButton {
                        nx,
                        ny,
                        down,
                        right: false,
                    },
                    w,
                    h,
                )
            }
            PhoneInput::MouseButton {
                nx,
                ny,
                down,
                right: false,
            } => {
                let (x, y) = point(nx, ny, w, h);
                if down {
                    self.start = Some((x, y));
                    return None;
                }
                let (a, b) = self.start.take()?;
                Some(if x.abs_diff(a) + y.abs_diff(b) < 12 {
                    format!("tap {x} {y}")
                } else {
                    format!("swipe {a} {b} {x} {y} 280")
                })
            }
            PhoneInput::MouseWheel { delta_y: d } | PhoneInput::PadScroll(d) => {
                let (a, b) = if d < 0 {
                    (h * 3 / 4, h / 4)
                } else {
                    (h / 4, h * 3 / 4)
                };
                Some(format!("swipe {} {a} {} {b} 260", w / 2, w / 2))
            }
            PhoneInput::MouseButton {
                right: true,
                down: false,
                ..
            }
            | PhoneInput::HistoryBack
            | PhoneInput::PadBack => Some("keyevent 4".into()),
            PhoneInput::Key { vk: 36, down: true } => Some("keyevent 3".into()),
            PhoneInput::Key { vk: 8, down: true } => Some("keyevent 67".into()),
            PhoneInput::Key { vk: 13, down: true } => Some("keyevent 66".into()),
            PhoneInput::Key { vk: 37, down: true } => Some("keyevent 21".into()),
            PhoneInput::Key { vk: 39, down: true } => Some("keyevent 22".into()),
            PhoneInput::Char(' ') => Some("keyevent 62".into()),
            PhoneInput::PadPlayPause => Some("keyevent 85".into()),
            PhoneInput::Char(c) if c.is_ascii_alphanumeric() => Some(format!("text {c}")),
            _ => None,
        }
    }
}
fn run(
    root: PathBuf,
    active: Arc<AtomicBool>,
    rx: mpsc::Receiver<PhoneInput>,
    frames: mpsc::SyncSender<Frame>,
    desktop: bool,
    cfg: Settings,
) {
    let _guard = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    if !active.load(Ordering::Acquire) {
        return;
    }
    let mut vm = None;
    if !ours(&root) {
        // A device may be visible but still offline. Never replace an occupied port.
        let Some(devices) = adb(&root, &["devices"], 8) else {
            phone::diag_log("Dedicated ADB server (5041) unavailable");
            return;
        };
        let listed = String::from_utf8_lossy(&devices)
            .lines()
            .any(|s| s.split_ascii_whitespace().next() == Some(SERIAL));
        if !listed {
            vm = launch(&root, cfg.memory);
            if vm.is_none() {
                phone::diag_log("Could not start LarpPhone11");
                return;
            }
            phone::diag_log("LarpPhone11 cold boot requested");
        }
    }
    let start = Instant::now();
    let mut touch = Touch::default();
    let mut started = false;
    let mut display = None;
    let streaming = Arc::new(AtomicBool::new(true));
    let mut outside = 0u8;
    let mut last_check = Instant::now();
    while active.load(Ordering::Acquire) {
        if !started {
            if start.elapsed() > Duration::from_secs(360) {
                break;
            }
            if !ours(&root) {
                if vm.is_none() && start.elapsed() > Duration::from_secs(18) {
                    phone::diag_log("Cannot verify LarpPhone11 on emulator-5576");
                    break;
                }
                if vm
                    .as_mut()
                    .is_some_and(|c| matches!(c.try_wait(),Ok(Some(s)) if !s.success()))
                {
                    phone::diag_log("Emulator exited during boot");
                    break;
                }
                thread::sleep(Duration::from_secs(1));
                continue;
            }
            if !adb(&root, &["shell", "getprop", "sys.boot_completed"], 4)
                .is_some_and(|v| String::from_utf8_lossy(&v).trim() == "1")
            {
                if vm
                    .as_mut()
                    .is_some_and(|c| matches!(c.try_wait(),Ok(Some(s)) if !s.success()))
                {
                    break;
                }
                thread::sleep(Duration::from_secs(2));
                continue;
            }
            if !active.load(Ordering::Acquire) {
                break;
            }
            let _ = adb(&root, &["shell", "input", "keyevent", "224"], 5);
            if desktop {
                let _ = adb(&root, &["shell", "input", "keyevent", "3"], 5);
            } else {
                if !adb(&root, &["shell", "pm", "path", PACKAGE], 8)
                    .is_some_and(|v| v.starts_with(b"package:"))
                {
                    break;
                }
                if adb(
                    &root,
                    &[
                        "shell",
                        "monkey",
                        "-p",
                        PACKAGE,
                        "-c",
                        "android.intent.category.LAUNCHER",
                        "1",
                    ],
                    20,
                )
                .is_none()
                {
                    break;
                }
            }
            started = true;
            let _ = rx.try_iter().count();
            let sdk = root.clone();
            let sink = frames.clone();
            let live = streaming.clone();
            display = thread::Builder::new()
                .name("phone-frames".into())
                .spawn(move || {
                    let mut camera = stream::Capture::start(&sdk, cfg.width);
                    let mut missed = 0;
                    while live.load(Ordering::Acquire) {
                        if camera.poll(&sdk, &sink) {
                            thread::sleep(Duration::from_millis(8));
                            continue;
                        }
                        if let Some(frame) =
                            adb(&sdk, &["exec-out", "screencap"], 5).and_then(parse_frame)
                        {
                            missed = 0;
                            let _ = sink.try_send(frame);
                        } else {
                            missed += 1;
                            if missed >= 3 {
                                break;
                            }
                        }
                        thread::sleep(Duration::from_millis(36));
                    }
                })
                .ok();
            if display.is_none() {
                break;
            }
        }
        if last_check.elapsed() >= Duration::from_secs(3) {
            last_check = Instant::now();
            if !ours(&root) {
                break;
            }
            if !desktop && adb(&root, &["shell", "pidof", PACKAGE], 4).is_none_or(|s| s.is_empty())
            {
                outside += 1;
                if outside >= 2 {
                    phone::diag_log("Music process stopped, releasing Android session");
                    break;
                }
                continue;
            }
            outside = 0;
        }
        if display.as_ref().is_some_and(|h| h.is_finished()) {
            break;
        }
        let ev = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if !active.load(Ordering::Acquire) {
            break;
        }
        // Touch coordinates always refer to the physical AVD, even with scaled video.
        if let Some(action) = touch.action(ev, 432, 768) {
            let mut args = vec!["shell", "input"];
            args.extend(action.split_ascii_whitespace());
            if adb(&root, &args, 6).is_none() {
                phone::diag_log("Android input command failed");
            }
        }
    }
    streaming.store(false, Ordering::Release);
    if let Some(t) = display {
        let _ = t.join();
    }
    // Signal disconnection before cleanup so the WebView fallback can start immediately.
    drop(frames);
    if let Some(mut child) = vm {
        // Closing the phone during boot can precede the first ADB registration.
        for _ in 0..40 {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            if ours(&root) {
                let _ = adb(&root, &["emu", "kill"], 5);
                for _ in 0..50 {
                    if child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
    } else if started && ours(&root) {
        if !desktop {
            let _ = adb(&root, &["shell", "input", "keyevent", "127"], 5);
        }
        let _ = adb(&root, &["shell", "input", "keyevent", "3"], 5);
    }
}
impl Session {
    pub fn start(desktop: bool) -> Option<Self> {
        let root = sdk_path(&crate::home())?;
        let cfg = Settings::load(&crate::home());
        if !desktop && !crate::home().join("phone-music-android.enabled").is_file() {
            return None;
        }
        if !root.is_absolute()
            || !root.join("avd/LarpPhone11.ini").is_file()
            || !root.join("platform-tools/adb.exe").is_file()
            || !root.join("emulator/emulator.exe").is_file()
        {
            return None;
        }
        let (tx, rx) = mpsc::sync_channel(32);
        let (frames, ready) = mpsc::sync_channel(1);
        let active = Arc::new(AtomicBool::new(true));
        let token = active.clone();
        thread::Builder::new()
            .name("phone-android".into())
            .spawn(move || run(root, token, rx, frames, desktop, cfg))
            .ok()?;
        phone::diag_log(if desktop {
            "Android 11 home requested"
        } else {
            "Android 11 requested for NetEase Cloud Music"
        });
        Some(Self {
            tx,
            active,
            ready,
            first: true,
            last_scroll: None,
        })
    }
    pub fn pump(&mut self) -> bool {
        match self.ready.try_recv() {
            Ok(f) if matches!(phone::active_app(), PhoneApp::Music | PhoneApp::Android) => {
                if self.first {
                    phone::diag_log("Android framebuffer connected");
                    self.first = false;
                }
                phone::submit_frame(f.w, f.h, &f.pixels)
            }
            Err(mpsc::TryRecvError::Disconnected) => return false,
            _ => {}
        }
        for ev in phone::take_inputs() {
            if self.first {
                continue;
            }
            match ev {
                // A held controller scroll axis may produce 100+ events a second.
                PhoneInput::MouseWheel { delta_y: d } | PhoneInput::PadScroll(d) => {
                    if d == 0
                        || self
                            .last_scroll
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(330))
                    {
                        continue;
                    }
                    self.last_scroll = Some(Instant::now());
                }
                PhoneInput::Key {
                    vk: 8 | 13 | 36 | 37 | 39,
                    down: true,
                }
                | PhoneInput::MouseButton { .. }
                | PhoneInput::HistoryBack
                | PhoneInput::PadBack
                | PhoneInput::PadClick(_)
                | PhoneInput::PadPlayPause
                | PhoneInput::Char(_) => {}
                _ => continue,
            }
            let _ = self.tx.try_send(ev);
        }
        true
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a configured LarpPhone11 emulator and the official app"]
    fn live_android_music() {
        let root = PathBuf::from(std::env::var_os("PHONE_SDK_TEST").expect("PHONE_SDK_TEST"));
        assert!(ours(&root), "Start the dedicated emulator before testing");
        let active = Arc::new(AtomicBool::new(true));
        let token = active.clone();
        let (_tx, rx) = mpsc::sync_channel(4);
        let (frames, ready) = mpsc::sync_channel(1);
        let dir = root.clone();
        let worker = thread::spawn(move || run(dir, token, rx, frames, false, Settings::read("")));
        let mut checked = false;
        let mut last_valid = false;
        let mut consecutive = 0;
        for _ in 0..25 {
            match ready.recv_timeout(Duration::from_secs(2)) {
                Ok(f) => {
                    assert_eq!(f.pixels.len(), (f.w * f.h * 4) as usize);
                    last_valid = f.pixels.chunks_exact(4).any(|p| p[0..3] != f.pixels[0..3]);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let top =
                adb(&root, &["shell", "dumpsys", "activity", "activities"], 15).unwrap_or_default();
            let text = String::from_utf8_lossy(&top);
            if text
                .lines()
                .any(|l| l.contains("ResumedActivity") && l.contains(PACKAGE))
                && last_valid
            {
                consecutive += 1;
                eprintln!("NetEase foreground sample {consecutive}");
                if consecutive >= 6 {
                    checked = true;
                    break;
                }
            } else {
                consecutive = 0;
            }
            thread::sleep(Duration::from_secs(2));
        }
        active.store(false, Ordering::Release);
        worker.join().unwrap();
        assert!(checked, "NetEase did not reach the foreground");
    }

    #[test]
    #[ignore = "requires the dedicated Android 11 emulator, launches its clock"]
    fn live_android_home() {
        let root = PathBuf::from(std::env::var_os("PHONE_SDK_TEST").expect("PHONE_SDK_TEST"));
        let cold = std::env::var_os("PHONE_TEST_COLD_BOOT").is_some();
        assert_eq!(
            ours(&root),
            !cold,
            "Use a running dedicated emulator or enable cold boot test"
        );
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::sync_channel(10);
        let (frames, ready) = mpsc::sync_channel(1);
        let dir = root.clone();
        let token = active.clone();
        let cfg = if let Some(file) = std::env::var_os("LARP_EXE") {
            let path = PathBuf::from(file);
            let home = path.parent().unwrap().parent().unwrap();
            if home.join("mods/LarpPhone-Android/phone.ini").is_file() {
                let discovered = sdk_path(home).unwrap();
                assert_eq!(
                    std::fs::canonicalize(&discovered).unwrap(),
                    std::fs::canonicalize(&root).unwrap()
                );
                Settings::load(home)
            } else {
                Settings::read("")
            }
        } else {
            Settings::read("")
        };
        eprintln!("Live phone settings {:?}", cfg);
        let worker = thread::spawn(move || run(dir, token, rx, frames, true, cfg));
        let next = || {
            ready
                .recv_timeout(Duration::from_secs(if cold { 360 } else { 25 }))
                .expect("Android frame")
        };
        let frame = next();
        assert_eq!((frame.w, frame.h), (cfg.width, cfg.width * 16 / 9));
        let top = || {
            let b = adb(&root, &["shell", "dumpsys", "activity", "activities"], 10).unwrap();
            String::from_utf8_lossy(&b)
                .lines()
                .find(|l| l.contains("ResumedActivity"))
                .unwrap_or("")
                .to_owned()
        };
        let deadline = Instant::now() + Duration::from_secs(35);
        while !top().contains("launcher") {
            assert!(Instant::now() < deadline, "Launcher not ready");
            thread::sleep(Duration::from_millis(500));
        }
        thread::sleep(Duration::from_secs(if cold { 6 } else { 2 }));
        let gesture = |nx: f32, ny: f32, down| {
            tx.send(PhoneInput::MouseButton {
                nx,
                ny,
                down,
                right: false,
            })
            .unwrap()
        };
        // The launcher can still be finishing its startup animation after boot_completed.
        let mut bounds = None;
        for attempt in 1..=3 {
            gesture(0.5, 0.73, true);
            gesture(0.5, 0.13, false);
            let begin = Instant::now();
            let mut count = 0;
            let mut last = None;
            let mut span = Duration::ZERO;
            while begin.elapsed() < Duration::from_secs(2) {
                if let Ok(f) = ready.recv_timeout(Duration::from_millis(35)) {
                    assert_eq!(
                        f.pixels.len(),
                        (cfg.width * cfg.width * 16 / 9 * 4) as usize
                    );
                    if let Some(at) = last {
                        span += Instant::now().duration_since(at);
                    }
                    last = Some(Instant::now());
                    count += 1;
                }
            }
            eprintln!(
                "Drawer movement: {count} frames in {:.3}s",
                span.as_secs_f32()
            );
            let xml = adb(&root, &["exec-out", "uiautomator", "dump", "/dev/tty"], 15)
                .unwrap_or_default();
            let layout = String::from_utf8_lossy(&xml);
            if let Some(icon) = layout.split("<node").find(|s| {
                ["Clock", "时钟", "時鐘", "時計"]
                    .iter()
                    .any(|label| s.contains(&format!("text=\"{label}\"")))
                    && s.contains("nexuslauncher:id/icon")
            }) {
                bounds = icon
                    .split("bounds=\"")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                    .map(str::to_owned);
                break;
            }
            eprintln!(
                "Drawer not ready on attempt {attempt}, UI length {}, activity {}",
                xml.len(),
                top()
            );
        }
        let bounds = bounds.expect("Swipe must open the Android app drawer");
        let xy: Vec<u32> = bounds
            .split(|ch: char| !ch.is_ascii_digit())
            .filter_map(|s| s.parse().ok())
            .collect();
        assert_eq!(xy.len(), 4);
        for down in [true, false] {
            gesture(
                (xy[0] + xy[2]) as f32 / 862.,
                (xy[1] + xy[3]) as f32 / 1534.,
                down,
            );
        }
        eprintln!("Swiped open app drawer, tapped Clock at {bounds}");
        thread::sleep(Duration::from_secs(3));
        assert!(top().contains("deskclock"), "Expected clock in foreground");
        let mut clock = next();
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            let Ok(f) = ready.recv_timeout(Duration::from_millis(180)) else {
                break;
            };
            clock = f;
        }
        assert_ne!(frame.pixels, clock.pixels);
        tx.send(PhoneInput::HistoryBack).unwrap();
        thread::sleep(Duration::from_secs(3));
        let after = top();
        eprintln!(
            "Android 11 frame {}x{}, after Back: {}",
            clock.w, clock.h, after
        );
        assert!(after.contains("launcher"));
        if std::env::var_os("PHONE_EDIT_TEST").is_some() {
            // Test only on the dedicated AVD's local Settings search, not a web search.
            let dump = || {
                String::from_utf8(
                    adb(&root, &["exec-out", "uiautomator", "dump", "/dev/tty"], 15).unwrap(),
                )
                .unwrap()
            };
            let ime = || {
                String::from_utf8_lossy(
                    &adb(&root, &["shell", "dumpsys", "input_method"], 5).unwrap(),
                )
                .contains("mInputShown=true")
            };
            adb(
                &root,
                &["shell", "am", "start", "-a", "android.settings.SETTINGS"],
                10,
            )
            .unwrap();
            thread::sleep(Duration::from_secs(1));
            assert!(dump().contains("search_action_bar_title"));
            for down in [true, false] {
                gesture(0.34, 0.1, down);
            }
            thread::sleep(Duration::from_secs(1));
            assert!(dump().contains("android:id/search_src_text"));
            let button = |nx| {
                for down in [true, false] {
                    crate::controls::route(
                        PhoneInput::MouseButton {
                            nx,
                            ny: 0.96,
                            down,
                            right: false,
                        },
                        |e| tx.send(e).unwrap(),
                    );
                }
            };
            for c in ['a', 'b', 'c'] {
                tx.send(PhoneInput::Char(c)).unwrap();
            }
            tx.send(PhoneInput::Key { vk: 37, down: true }).unwrap();
            thread::sleep(Duration::from_secs(2));
            assert!(dump().contains("text=\"abc\""));
            button(0.5);
            thread::sleep(Duration::from_secs(1));
            let deleted = dump().contains("text=\"ac\"");
            let shown = ime();
            button(0.83);
            thread::sleep(Duration::from_secs(1));
            let submitted = !ime();
            eprintln!(
                "Android Settings search: abc -> ac {deleted}, IME open {shown}, hidden after confirm {submitted}"
            );
            button(0.16);
            thread::sleep(Duration::from_millis(750));
            assert!(deleted && shown && submitted);
        }
        active.store(false, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(ours(&root), !cold, "Only the plugin-owned AVD should stop");
    }

    #[test]
    #[ignore = "compares live binary stream against the static LarpPhone11 launcher"]
    fn live_android_rgb_alignment() {
        let root = PathBuf::from(std::env::var_os("PHONE_SDK_TEST").expect("PHONE_SDK_TEST"));
        assert!(ours(&root));
        let _guard = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
        let home = || adb(&root, &["shell", "input", "keyevent", "3"], 6).unwrap();
        let reference = || {
            adb(&root, &["exec-out", "screencap"], 6)
                .and_then(parse_frame)
                .unwrap()
        };
        home();
        thread::sleep(Duration::from_millis(1200));
        let (tx, rx) = mpsc::sync_channel(1);
        let mut capture = stream::Capture::start(&root, 432);
        let mut wait = |timeout: Duration| {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                assert!(
                    capture.poll(&root, &tx),
                    "Binary display failed or fell back"
                );
                if let Ok(frame) = rx.try_recv() {
                    return Some(frame);
                }
                thread::sleep(Duration::from_millis(5));
            }
            None
        };
        let compare = |frame: &Frame| {
            let reference = reference();
            assert_eq!((frame.w, frame.h), (432, 768));
            assert_eq!(frame.pixels.len(), reference.pixels.len());
            // Ignore only the status bar for assertions: its clock can tick between reads.
            let changed = frame
                .pixels
                .chunks_exact(4)
                .zip(reference.pixels.chunks_exact(4))
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            let body = changed.iter().filter(|&&i| i >= 432 * 32).count();
            eprintln!(
                "RGB comparison: {} differing pixels out of {}, {} below the status bar",
                changed.len(),
                432 * 768,
                body
            );
            assert!(body < 432 * 768 / 1000, "Launcher shifted or recolored");
        };
        let frame = wait(Duration::from_secs(5)).expect("first frame");
        compare(&frame);
        // Optional local-only fixture for the matching D3D12 readback test.
        if let Some(dir) = std::env::var_os("PHONE_TEST_PIXELS_DIR") {
            std::fs::write(PathBuf::from(dir).join("launcher.bgra"), &frame.pixels).unwrap();
        }
        for _ in 0..2 {
            adb(
                &root,
                &["shell", "input", "swipe", "216", "565", "216", "130", "500"],
                5,
            )
            .unwrap();
            let mut motion = 0;
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(1400) {
                if wait(Duration::from_millis(40)).is_some() {
                    motion += 1;
                }
            }
            home();
            let start = Instant::now();
            let mut last = None;
            while start.elapsed() < Duration::from_millis(2000) {
                if let Some(frame) = wait(Duration::from_millis(50)) {
                    last = Some(frame);
                    motion += 1;
                }
            }
            eprintln!("Frames sampled in transition: {motion}");
            assert!(motion >= 3);
            compare(&last.expect("frame after returning home"));
        }
    }

    #[test]
    fn settings_only_accept_supported_values() {
        assert_eq!(
            Settings::read("memory_mb=8\nstream_width=4294967295"),
            Settings {
                memory: 2048,
                width: 432
            }
        );
        assert_eq!(
            Settings::read("memory_mb=3072\nstream_width=288"),
            Settings {
                memory: 3072,
                width: 288
            }
        );
    }
    #[test]
    fn frames_are_bounded_and_color_correct() {
        for padding in [0, 4] {
            let mut bytes = vec![1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
            bytes.extend(vec![0; padding]);
            bytes.extend([42, 80, 90, 0]);
            assert_eq!(parse_frame(bytes).unwrap().pixels, [90, 80, 42, 255]);
        }
        assert!(parse_frame(vec![255; 16]).is_none());
        assert!(parse_frame(vec![0; 8]).is_none());
    }
    #[test]
    fn tap_drag_back_and_untrusted_text() {
        let mut t = Touch::default();
        let click = |nx, down| PhoneInput::MouseButton {
            nx,
            ny: 0.,
            down,
            right: false,
        };
        assert!(t.action(click(1., true), 432, 768).is_none());
        assert_eq!(
            t.action(click(1., false), 432, 768).as_deref(),
            Some("tap 431 0")
        );
        t.action(click(0., true), 432, 768);
        assert_eq!(
            t.action(click(1., false), 432, 768).as_deref(),
            Some("swipe 0 0 431 0 280")
        );
        assert_eq!(
            t.action(PhoneInput::HistoryBack, 432, 768).as_deref(),
            Some("keyevent 4")
        );
        assert!(t.action(PhoneInput::Char(';'), 432, 768).is_none());
    }
}
