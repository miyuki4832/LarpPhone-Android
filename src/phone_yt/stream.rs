//! Android 11 virtual display -> RGB24 on a binary ADB pipe. Nothing is saved.
use super::{
    Arc, Child, Duration, Frame, Instant, Mutex, Path, Read, adb_command, mpsc, phone, thread,
};
use std::sync::atomic::{AtomicBool, Ordering};

struct Pipe {
    child: Child,
    reader: thread::JoinHandle<()>,
}
struct Last(Option<Frame>);
pub(super) struct Capture {
    pipe: Option<Pipe>,
    latest: Arc<Mutex<Last>>,
    received: Arc<AtomicBool>,
    started: Instant,
    width: u32,
    failed: bool,
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop()
    }
}
impl Capture {
    pub fn start(root: &Path, width: u32) -> Self {
        let mut screen = Self {
            pipe: None,
            latest: Arc::new(Mutex::new(Last(None))),
            received: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            width,
            failed: false,
        };
        screen.open(root);
        screen
    }
    fn stop(&mut self) {
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.child.kill();
            let _ = pipe.child.wait();
            let _ = pipe.reader.join();
        }
    }
    fn open(&mut self, root: &Path) {
        self.stop();
        let (w, h) = (self.width, self.width * 16 / 9);
        self.started = Instant::now();
        self.received.store(false, Ordering::Release);
        let seen = self.received.clone();
        let latest = self.latest.clone();
        let line = format!(
            "exec screenrecord --time-limit 175 --output-format=raw-frames --size {w}x{h} -"
        );
        let Ok(mut child) = adb_command(root).args(["shell", "-T", &line]).spawn() else {
            self.failed = true;
            return;
        };
        let Some(mut pipe) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            self.failed = true;
            return;
        };
        let worker = thread::Builder::new()
            .name("phone-display".into())
            .spawn(move || {
                let mut raw = vec![0u8; (w * h * 3) as usize];
                let mut spare = Vec::new();
                while pipe.read_exact(&mut raw).is_ok() {
                    spare.resize((w * h * 4) as usize, 0);
                    unpack(&raw, &mut spare);
                    if !seen.swap(true, Ordering::AcqRel) {
                        phone::diag_log(&format!("Android live RGB stream connected {w}x{h}"));
                    }
                    let mut lock = latest.lock().unwrap_or_else(|e| e.into_inner());
                    let old = lock.0.replace(Frame {
                        w,
                        h,
                        pixels: spare,
                    });
                    spare = old.map_or_else(Vec::new, |f| f.pixels);
                }
            });
        match worker {
            Ok(reader) => self.pipe = Some(Pipe { child, reader }),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                self.failed = true;
            }
        }
    }
    // An unchanged Android desktop legitimately sends no frames. Only time out
    // the initial handshake, and renew before screenrecord's 180 s cap.
    pub fn poll(&mut self, root: &Path, frames: &mpsc::SyncSender<Frame>) -> bool {
        if self.failed {
            return false;
        }
        let elapsed = self.started.elapsed();
        let ended = self.pipe.as_ref().is_none_or(|p| p.reader.is_finished());
        if elapsed >= Duration::from_secs(168) {
            self.open(root);
        } else if ended
            || (elapsed > Duration::from_secs(6) && !self.received.load(Ordering::Acquire))
        {
            self.stop();
            self.failed = true;
            phone::diag_log("RGB stream unavailable; falling back to screencap");
            return false;
        }
        let mut lock = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(frame) = lock.0.take() {
            if let Err(mpsc::TrySendError::Full(frame)) = frames.try_send(frame) {
                lock.0 = Some(frame);
            }
        }
        true
    }
}
fn unpack(rgb: &[u8], bgra: &mut [u8]) {
    for (input, output) in rgb.chunks_exact(3).zip(bgra.chunks_exact_mut(4)) {
        output.copy_from_slice(&[input[2], input[1], input[0], 255]);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rgb_to_bgra() {
        let mut pixels = [0; 8];
        unpack(&[10, 20, 30, 210, 220, 230], &mut pixels);
        assert_eq!(pixels, [30, 20, 10, 255, 230, 220, 210, 255]);
    }
}
