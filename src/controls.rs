//! Keep both the desktop and the browser fully visible above the soft keys.
use crate::phone_screen::{PhoneInput, cursor_norm};
use std::sync::Mutex;

const STRIP: &[u8; 512 * 80 * 4] = include_bytes!("../icons/controls.bgra");
const VIEW: f32 = 944. / 1024.;
static PRESS: Mutex<Option<u8>> = Mutex::new(None);

pub fn height(h: u32) -> u32 {
    ((h as f32 * VIEW).round() as u32).max(1)
}
pub fn content_y(y: f32) -> f32 {
    (y / VIEW).clamp(0., 1.)
}
fn column(x: f32) -> u8 {
    ((x * 3.) as u8).min(2)
}
pub fn pixel(x: u32, y: u32, w: u32, h: u32, hover: Option<u8>) -> [u8; 4] {
    let col = (x * 512 / w).min(511);
    let index = ((y * 80 / h).min(79) * 512 + col) as usize * 4;
    let mut p = [STRIP[index], STRIP[index + 1], STRIP[index + 2], 255];
    if hover == Some((col * 3 / 512) as u8) {
        for ch in &mut p[..3] {
            *ch = ch.saturating_add(24);
        }
    }
    p
}
pub fn hover(cursor: (f32, f32, bool)) -> Option<u8> {
    (cursor.2 && cursor.1 >= VIEW).then(|| column(cursor.0))
}
pub fn reset() {
    *PRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn route(ev: PhoneInput, mut send: impl FnMut(PhoneInput)) {
    let mut pressed = PRESS.lock().unwrap_or_else(|e| e.into_inner());
    let ev = if let PhoneInput::PadClick(down) = ev {
        let (nx, ny, _) = cursor_norm();
        PhoneInput::MouseButton {
            nx,
            ny,
            down,
            right: false,
        }
    } else {
        ev
    };
    map(&mut pressed, ev, &mut send);
}
fn map(pressed: &mut Option<u8>, ev: PhoneInput, send: &mut impl FnMut(PhoneInput)) {
    match ev {
        PhoneInput::MouseButton {
            nx,
            ny,
            down,
            right,
        } => {
            if !right {
                if down {
                    *pressed = (ny >= VIEW).then(|| column(nx));
                    if pressed.is_some() {
                        return;
                    }
                } else if let Some(n) = pressed.take() {
                    if ny >= VIEW && column(nx) == n {
                        if n == 0 {
                            send(PhoneInput::HistoryBack);
                        } else {
                            let vk = if n == 1 { 8 } else { 13 };
                            for down in [true, false] {
                                send(PhoneInput::Key { vk, down });
                            }
                        }
                    }
                    return;
                }
            }
            send(PhoneInput::MouseButton {
                nx,
                ny: content_y(ny),
                down,
                right,
            });
        }
        PhoneInput::MouseMove { nx, ny } if pressed.is_none() => send(PhoneInput::MouseMove {
            nx,
            ny: content_y(ny),
        }),
        PhoneInput::MouseMove { .. } => {}
        _ => send(ev),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn back_delete_confirm_drag_and_viewport() {
        let press = |nx, ny, down| PhoneInput::MouseButton {
            nx,
            ny,
            down,
            right: false,
        };
        let mut events = Vec::new();
        let mut held = None;
        for nx in [0.15, 0.5, 0.82] {
            for down in [true, false] {
                map(&mut held, press(nx, 0.96, down), &mut |ev| events.push(ev));
            }
        }
        assert!(matches!(
            events.as_slice(),
            [
                PhoneInput::HistoryBack,
                PhoneInput::Key { vk: 8, down: true },
                PhoneInput::Key { vk: 8, down: false },
                PhoneInput::Key { vk: 13, down: true },
                PhoneInput::Key {
                    vk: 13,
                    down: false
                }
            ]
        ));
        events.clear();
        map(&mut held, press(0.5, 0.98, true), &mut |e| events.push(e));
        map(&mut held, press(0.5, 0.3, false), &mut |e| events.push(e));
        assert!(events.is_empty());
        map(&mut held, press(0.5, VIEW / 2., true), &mut |e| {
            events.push(e)
        });
        map(&mut held, press(0.5, 0.98, false), &mut |e| events.push(e));
        assert!(matches!(
            events.as_slice(),
            [
                PhoneInput::MouseButton {
                    ny: 0.5,
                    down: true,
                    ..
                },
                PhoneInput::MouseButton {
                    ny: 1.,
                    down: false,
                    ..
                }
            ]
        ));
        assert_eq!(height(1024), 944);
        assert_eq!(pixel(511, 79, 512, 80, Some(2))[3], 255);
    }
}
