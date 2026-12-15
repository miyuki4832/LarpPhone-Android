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
        latest.lock().unwrap_or_else(|e| e.into_inner()).0 = None;
        let line =
            format!("exec screenrecord --time-limit 175 --output-format=frames --size {w}x{h} -");
        // On Windows adb shell -T can still expand LF bytes to CRLF in binary
        // pixels. exec-out keeps the pipe binary. Never strip CRs from RGB data.
        let Ok(mut child) = adb_command(root).args(["exec-out", &line]).spawn() else {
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
                while read_frame(&mut pipe, w, h, &mut raw).is_ok() {
                    spare.resize((w * h * 4) as usize, 0);
                    unpack(&raw, &mut spare);
                    if !seen.swap(true, Ordering::AcqRel) {
                        phone::diag_log(&format!("Android framed RGB stream connected {w}x{h}"));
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
// Android 11 screenrecord --output-format=frames prepends five little-endian
// words. The size excludes its own four bytes, but includes the other four words.
// Reject a bad header before touching the payload. Returning ends this reader
// so poll() falls back to screencap instead of publishing misaligned pixels.
fn read_frame(input: &mut impl Read, w: u32, h: u32, rgb: &mut [u8]) -> std::io::Result<()> {
    let mut header = [0; 20];
    input.read_exact(&mut header)?;
    let expected = [rgb.len() as u32 + 16, w, h, w * 3, 3];
    if !header
        .chunks_exact(4)
        .zip(expected)
        .all(|(actual, word)| actual == word.to_le_bytes())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Unexpected Android RGB frame header",
        ));
    }
    input.read_exact(rgb)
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
    fn preserves_binary_line_endings_and_frame_boundaries() {
        let mut packet = vec![];
        for n in [22u32, 2, 1, 6, 3] {
            packet.extend(n.to_le_bytes());
        }
        let pixels = [10, 13, 10, 0, 255, 26];
        packet.extend(pixels);
        let mut data = packet.repeat(100);
        data.extend(&packet[..25]);
        let mut reader = std::io::BufReader::with_capacity(7, data.as_slice());
        let mut rgb = [0; 6];
        for _ in 0..100 {
            read_frame(&mut reader, 2, 1, &mut rgb).unwrap();
            assert_eq!(rgb, pixels);
        }
        assert_eq!(
            read_frame(&mut reader, 2, 1, &mut rgb).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        for i in [0, 4, 8, 12, 16] {
            let mut bad = packet.clone();
            bad[i] ^= 1;
            assert_eq!(
                read_frame(&mut &bad[..], 2, 1, &mut rgb)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidData
            );
        }
        let mut shifted = packet.repeat(2);
        shifted.insert(20, 13);
        let mut input = &shifted[..];
        read_frame(&mut input, 2, 1, &mut rgb).unwrap();
        assert!(read_frame(&mut input, 2, 1, &mut rgb).is_err());
    }
    #[test]
    fn rgb_to_bgra() {
        let mut pixels = [0; 8];
        unpack(&[10, 20, 30, 210, 220, 230], &mut pixels);
        assert_eq!(pixels, [30, 20, 10, 255, 230, 220, 210, 255]);
    }
}
