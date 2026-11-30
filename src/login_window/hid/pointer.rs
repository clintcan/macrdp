//! Pointer translation for the virtual HID mouse. Pure logic, tested on every
//! platform; the macOS calls (warp, cursor reads) live in `platform.rs`.
//!
//! RDP sends absolute positions; the Karabiner pointing device is relative
//! only (int8 per report) and macOS accelerates it, so the cursor is placed
//! with `CGWarpMouseCursorPosition` at the absolute target and HID carries
//! only buttons and the wheel.

use ironrdp_server::MouseButton;

/// Largest value in one pointing report field (the device's range).
pub const STEP_MAX: i32 = 127;
/// RDP wheel units per HID wheel count (one notch is 120 units).
pub const WHEEL_UNITS_PER_COUNT: i32 = 120;

/// A display's bounds in global points: origin x, origin y, width, height.
pub type Bounds = (f64, f64, f64, f64);

/// Maps an RDP client coordinate in a `dw`×`dh` frame to a global point
/// on the display, inside it. With `letterbox`, the Mac's picture sits
/// centered inside the client frame with bars, and a point in a bar lands on
/// the nearest edge (the same math as the CGEvent handler's mapping).
pub fn map_client_to_display(
    x: u16,
    y: u16,
    dw: u16,
    dh: u16,
    bounds: Bounds,
    letterbox: bool,
) -> (f64, f64) {
    let (ox, oy, sw, sh) = bounds;
    let dwf = f64::from(dw.max(1));
    let dhf = f64::from(dh.max(1));
    let (mx, my) = if letterbox {
        let mac_aspect = sw / sh.max(1.0);
        let out_aspect = dwf / dhf;
        let (cw, ch) = if out_aspect > mac_aspect {
            (dhf * mac_aspect, dhf)
        } else {
            (dwf, dwf / mac_aspect)
        };
        let off_x = (dwf - cw) / 2.0;
        let off_y = (dhf - ch) / 2.0;
        let fx = ((f64::from(x) - off_x) / cw).clamp(0.0, 1.0);
        let fy = ((f64::from(y) - off_y) / ch).clamp(0.0, 1.0);
        (fx * sw, fy * sh)
    } else {
        (f64::from(x) * sw / dwf, f64::from(y) * sh / dhf)
    };
    inside((ox + mx, oy + my), bounds)
}

/// The nearest point inside the display (last pixel row and column included).
pub fn inside(p: (f64, f64), bounds: Bounds) -> (f64, f64) {
    let (ox, oy, sw, sh) = bounds;
    (
        p.0.clamp(ox, ox + (sw - 1.0).max(0.0)),
        p.1.clamp(oy, oy + (sh - 1.0).max(0.0)),
    )
}

/// Splits a relative amount into reports of at most ±127 per axis. Both axes
/// advance together (a straight line), and the steps sum exactly to the move.
pub fn split_steps(dx: i32, dy: i32) -> Vec<(i8, i8)> {
    let n = dx
        .unsigned_abs()
        .div_ceil(STEP_MAX as u32)
        .max(dy.unsigned_abs().div_ceil(STEP_MAX as u32)) as i64;
    let (dx, dy) = (i64::from(dx), i64::from(dy));
    let mut out = Vec::with_capacity(n as usize);
    let (mut sent_x, mut sent_y) = (0i64, 0i64);
    for i in 1..=n {
        // Cumulative target after step i, rounded toward zero; the last step
        // lands exactly on (dx, dy).
        let cx = dx * i / n;
        let cy = dy * i / n;
        out.push(((cx - sent_x) as i8, (cy - sent_y) as i8));
        sent_x = cx;
        sent_y = cy;
    }
    out
}

/// The buttons-bitmask bit for an RDP mouse button (bit 0 = HID button 1).
pub fn button_bit(button: MouseButton) -> Option<u32> {
    match button {
        MouseButton::Left => Some(1 << 0),
        MouseButton::Right => Some(1 << 1),
        MouseButton::Middle => Some(1 << 2),
        MouseButton::X1 => Some(1 << 3),
        MouseButton::X2 => Some(1 << 4),
        _ => None,
    }
}

/// Collects RDP wheel units (clients send a notch as 120, or as many small
/// slices) into whole HID wheel counts. A reversal starts from zero.
#[derive(Debug, Default, Clone, Copy)]
pub struct WheelAccumulator {
    vertical: i32,
    horizontal: i32,
}

impl WheelAccumulator {
    /// Adds units (positive = up / right, the HID wheel's sense) and returns
    /// the (vertical, horizontal) counts to send. Each event gives at most
    /// ±[`STEP_MAX`] counts per axis (one report); the excess is dropped, so
    /// a huge delta can't flood the helper queue.
    pub fn add(&mut self, vertical: i32, horizontal: i32) -> Vec<(i8, i8)> {
        let v = take_counts(&mut self.vertical, vertical);
        let h = take_counts(&mut self.horizontal, horizontal);
        split_steps(v, h)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

fn take_counts(accum: &mut i32, delta: i32) -> i32 {
    if delta != 0 && *accum != 0 && (*accum < 0) != (delta < 0) {
        *accum = 0;
    }
    *accum = accum.saturating_add(delta);
    let counts = *accum / WHEEL_UNITS_PER_COUNT;
    *accum -= counts * WHEEL_UNITS_PER_COUNT;
    counts.clamp(-STEP_MAX, STEP_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Bounds = (0.0, 0.0, 1920.0, 1080.0);

    #[test]
    fn direct_mapping_scales_and_offsets() {
        assert_eq!(
            map_client_to_display(960, 540, 1920, 1080, DISPLAY, false),
            (960.0, 540.0)
        );
        // 2x HiDPI display in points.
        assert_eq!(
            map_client_to_display(100, 50, 1920, 1080, (0.0, 0.0, 960.0, 540.0), false),
            (50.0, 25.0)
        );
        // A display not at the origin.
        assert_eq!(
            map_client_to_display(0, 0, 1920, 1080, (1512.0, 0.0, 1920.0, 1080.0), false),
            (1512.0, 0.0)
        );
    }

    #[test]
    fn mapping_stays_inside_the_display() {
        assert_eq!(
            map_client_to_display(1920, 1080, 1920, 1080, DISPLAY, false),
            (1919.0, 1079.0)
        );
        assert_eq!(
            map_client_to_display(5000, 5000, 1920, 1080, DISPLAY, false),
            (1919.0, 1079.0)
        );
    }

    #[test]
    fn letterbox_mapping_skips_the_bars() {
        // 1512x982 Mac in a 1920x1080 client: content ~1663 wide, ~128 px bars.
        let mac = (0.0, 0.0, 1512.0, 982.0);
        let (x, _) = map_client_to_display(0, 540, 1920, 1080, mac, true);
        assert_eq!(x, 0.0); // in the left bar → left edge
        let (x, y) = map_client_to_display(960, 540, 1920, 1080, mac, true);
        assert!((x - 756.0).abs() < 1.0 && (y - 491.0).abs() < 1.0);
    }

    #[test]
    fn split_steps_sums_exactly_and_fits_int8() {
        for (dx, dy) in [
            (0, 0),
            (5, -3),
            (127, -127),
            (128, 0),
            (-300, 50),
            (1000, -999),
            (1, 400),
        ] {
            let steps = split_steps(dx, dy);
            let sx: i32 = steps.iter().map(|s| i32::from(s.0)).sum();
            let sy: i32 = steps.iter().map(|s| i32::from(s.1)).sum();
            assert_eq!((sx, sy), (dx, dy));
            assert!(steps.iter().all(|s| s.0 != i8::MIN && s.1 != i8::MIN));
        }
        assert!(split_steps(0, 0).is_empty());
        assert_eq!(split_steps(127, -127), vec![(127, -127)]);
        assert_eq!(split_steps(128, 0).len(), 2);
        assert_eq!(split_steps(-300, 50).len(), 3);
    }

    #[test]
    fn buttons_map_to_hid_bits() {
        assert_eq!(button_bit(MouseButton::Left), Some(1));
        assert_eq!(button_bit(MouseButton::Right), Some(2));
        assert_eq!(button_bit(MouseButton::Middle), Some(4));
        assert_eq!(button_bit(MouseButton::X1), Some(8));
        assert_eq!(button_bit(MouseButton::X2), Some(16));
    }

    #[test]
    fn wheel_collects_slices_into_counts() {
        let mut w = WheelAccumulator::default();
        assert!(w.add(40, 0).is_empty());
        assert!(w.add(40, 0).is_empty());
        assert_eq!(w.add(40, 0), vec![(1, 0)]);
        assert_eq!(w.add(-240, 120), vec![(-2, 1)]);
        // Reversal drops the leftover of the other direction.
        assert!(w.add(-60, 0).is_empty());
        assert_eq!(w.add(120, 0), vec![(1, 0)]);
        // A huge delta is clamped to one report of at most ±127 per axis.
        assert_eq!(w.add(120 * 300, 0), vec![(127, 0)]);
        assert_eq!(w.add(i32::MIN, i32::MAX), vec![(-127, 127)]);
        assert_eq!(w.add(i32::MAX, i32::MIN), vec![(127, -127)]);
    }
}
