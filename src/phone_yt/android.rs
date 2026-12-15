//! Optional local Android 11 backend for the NetEase Music phone tile.
//! Direct child processes only. No HTTP bridge and no APK-supplied command lines.
use crate::phone_screen::{self as phone, PhoneApp, PhoneInput};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const SERIAL: &str = "emulator-5576";
const PACKAGE: &str = "com.netease.cloudmusic";
const NO_WINDOW: u32 = 0x08000000;
const MAX_FRAME: usize = 4 * 1280 * 1280 + 16;

pub(super) struct Session {
    tx: mpsc::SyncSender<PhoneInput>,
    active: Arc<AtomicBool>,
    ready: mpsc::Receiver<Frame>,
    first: bool,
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
fn adb(root: &Path, args: &[&str], limit: u64) -> Option<Vec<u8>> {
    let mut child = Command::new(root.join("platform-tools/adb.exe"))
        .args(["-s", SERIAL])
        .args(args)
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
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
    adb(root, &["emu", "avd", "name"], 4)
        .is_some_and(|s| String::from_utf8_lossy(&s).lines().next() == Some("LarpPhone11"))
}
fn launch(root: &Path) -> Option<Child> {
    let log = std::fs::File::create(root.join("emulator.log")).ok()?;
    Command::new(root.join("emulator/emulator.exe"))
        .current_dir(root)
        .env("ANDROID_HOME", root)
        .env("ANDROID_SDK_ROOT", root)
        .env("ANDROID_AVD_HOME", root.join("avd"))
        .env("ANDROID_USER_HOME", root.join("device"))
        .env("TEMP", root.join("temp"))
        .env("TMP", root.join("temp"))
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
            "off",
            "-cores",
            "2",
            "-memory",
            "1536",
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
                let (a, b) = if d > 0 {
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
            PhoneInput::Key { vk: 8, down: true } => Some("keyevent 67".into()),
            PhoneInput::Key { vk: 13, down: true } => Some("keyevent 66".into()),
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
) {
    let mut vm = None;
    if !ours(&root) {
        if adb(&root, &["get-state"], 3).is_some() {
            return;
        }
        vm = launch(&root);
        if vm.is_none() {
            return;
        }
        phone::diag_log("LarpPhone11 cold boot requested");
    }
    let start = Instant::now();
    let mut touch = Touch::default();
    let mut started = false;
    let mut missed = 0;
    while active.load(Ordering::Acquire) {
        if !started {
            if start.elapsed() > Duration::from_secs(360) {
                break;
            }
            if !ours(&root)
                || !adb(&root, &["shell", "getprop", "sys.boot_completed"], 4)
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
            if !adb(&root, &["shell", "pm", "path", PACKAGE], 8)
                .is_some_and(|v| v.starts_with(b"package:"))
            {
                break;
            }
            let _ = adb(&root, &["shell", "input", "keyevent", "224"], 5);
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
            started = true;
            let _ = rx.try_iter().count();
        }
        if let Some(frame) = adb(&root, &["exec-out", "screencap"], 8).and_then(parse_frame) {
            let (w, h) = (frame.w, frame.h);
            missed = 0;
            if frames.try_send(frame).is_err() {
                thread::sleep(Duration::from_millis(30))
            }
            for ev in rx.try_iter().take(12) {
                if !active.load(Ordering::Acquire) {
                    break;
                }
                if let Some(action) = touch.action(ev, w, h) {
                    let mut args = vec!["shell", "input"];
                    args.extend(action.split_ascii_whitespace());
                    let _ = adb(&root, &args, 5);
                }
            }
        } else {
            missed += 1;
            if missed >= 3 || !ours(&root) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(90));
    }
    if ours(&root) {
        if vm.is_some() {
            let _ = adb(&root, &["emu", "kill"], 5);
        } else if started {
            let _ = adb(&root, &["shell", "input", "keyevent", "127"], 5);
        }
    }
}
impl Session {
    pub fn start() -> Option<Self> {
        let config = std::fs::read_to_string(crate::home().join("phone-android.txt")).ok()?;
        let root = PathBuf::from(config.trim().trim_start_matches('\u{feff}'));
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
            .spawn(move || run(root, token, rx, frames))
            .ok()?;
        phone::diag_log("Android 11 requested for NetEase Cloud Music");
        Some(Self {
            tx,
            active,
            ready,
            first: true,
        })
    }
    pub fn pump(&mut self) -> bool {
        match self.ready.try_recv() {
            Ok(f) if phone::active_app() == PhoneApp::Music => {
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
            if !self.first && !matches!(ev, PhoneInput::MouseMove { .. }) {
                let _ = self.tx.try_send(ev);
            }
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
        let worker = thread::spawn(move || run(dir, token, rx, frames));
        let mut checked = false;
        for _ in 0..25 {
            let f = ready
                .recv_timeout(Duration::from_secs(40))
                .expect("Android frame");
            assert_eq!(f.pixels.len(), (f.w * f.h * 4) as usize);
            let top =
                adb(&root, &["shell", "dumpsys", "activity", "activities"], 15).unwrap_or_default();
            let text = String::from_utf8_lossy(&top);
            if text
                .lines()
                .any(|l| l.contains("ResumedActivity") && l.contains(PACKAGE))
                && f.pixels.chunks_exact(4).any(|p| p[0..3] != f.pixels[0..3])
            {
                eprintln!("Live NetEase app frame {}x{}", f.w, f.h);
                checked = true;
                break;
            }
            thread::sleep(Duration::from_secs(2));
        }
        active.store(false, Ordering::Release);
        worker.join().unwrap();
        assert!(checked, "NetEase did not reach the foreground");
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
