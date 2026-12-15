//! Procedural magnifying-glass icon for the Bing search app.

pub(super) const ICON_SIZE: u16 = 256;

pub(super) fn generate_bing_icon_rgba8() -> Box<[u8]> {
    let size = ICON_SIZE as usize;
    let mut pixels = vec![0; size * size * 4];
    for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let x = (index % size) as f32 + 0.5 - size as f32 / 2.0;
        let y = (index / size) as f32 + 0.5 - size as f32 / 2.0;
        let coverage = (122.5 - x.hypot(y)).clamp(0.0, 1.0);
        if coverage == 0.0 {
            continue;
        }
        let lens = ((x + 16.0).hypot(y + 16.0) - 44.0).abs() < 7.0;
        let handle = (x - y).abs() < 10.0 && (29.0..=107.0).contains(&(x + y));
        let color = if lens || handle { [255, 255, 255] } else { [0, 96, 156] };
        pixel[..3].copy_from_slice(&color);
        pixel[3] = (coverage * 255.0).round() as u8;
    }
    pixels.into_boxed_slice()
}