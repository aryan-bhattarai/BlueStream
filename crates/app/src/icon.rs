//! Procedurally drawn app/tray icon (pure: state → RGBA pixels).
//! A round badge in the status colour with two white arrows (text both ways),
//! plus a red dot when there are unread messages.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconStatus {
    Connected,
    Connecting,
    Disconnected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconState {
    pub status: IconStatus,
    pub unread: bool,
}

pub fn status_rgb(s: IconStatus) -> [u8; 3] {
    match s {
        IconStatus::Connected => [0x1e, 0x88, 0xe5],
        IconStatus::Connecting => [0xf5, 0xa6, 0x23],
        IconStatus::Disconnected => [0x75, 0x75, 0x75],
    }
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

/// Coverage in [0,1] for a soft edge of ~1px at distance `d` from a boundary
/// (`d` < 0 inside).
fn coverage(d: f32, px: f32) -> f32 {
    (0.5 - d / px).clamp(0.0, 1.0)
}

/// Two opposing arrows: text flowing both ways.
const RUNE: [((f32, f32), (f32, f32)); 6] = [
    ((0.27, 0.38), (0.73, 0.38)),
    ((0.73, 0.38), (0.61, 0.27)),
    ((0.73, 0.38), (0.61, 0.49)),
    ((0.73, 0.62), (0.27, 0.62)),
    ((0.27, 0.62), (0.39, 0.51)),
    ((0.27, 0.62), (0.39, 0.73)),
];

/// Render a `size`×`size` RGBA image (straight alpha).
pub fn render(state: IconState, size: u32) -> Vec<u8> {
    let px = 1.0 / size as f32;
    let [r, g, b] = status_rgb(state.status);
    let stroke = 0.075_f32.max(1.2 * px);
    (0..size * size)
        .flat_map(|i| {
            let (x, y) = ((i % size) as f32 + 0.5, (i / size) as f32 + 0.5);
            let p = (x * px, y * px);
            // Circle badge.
            let badge = coverage(
                ((p.0 - 0.5).powi(2) + (p.1 - 0.5).powi(2)).sqrt() - 0.47,
                px,
            );
            let rune_d = RUNE
                .iter()
                .map(|(a, b)| dist_to_segment(p, *a, *b))
                .fold(f32::MAX, f32::min);
            let rune = coverage(rune_d - stroke / 2.0, px);
            // Unread dot (top-right) with a white ring.
            let dot_d = ((p.0 - 0.80).powi(2) + (p.1 - 0.20).powi(2)).sqrt();
            let (dot, ring) = if state.unread {
                (coverage(dot_d - 0.17, px), coverage(dot_d - 0.22, px))
            } else {
                (0.0, 0.0)
            };
            let mix = |base: f32, over: f32, a: f32| base * (1.0 - a) + over * a;
            let (mut cr, mut cg, mut cb) = (r as f32, g as f32, b as f32);
            cr = mix(cr, 255.0, rune);
            cg = mix(cg, 255.0, rune);
            cb = mix(cb, 255.0, rune);
            let alpha = badge.max(ring);
            cr = mix(cr, 255.0, ring * (1.0 - dot));
            cg = mix(cg, 255.0, ring * (1.0 - dot));
            cb = mix(cb, 255.0, ring * (1.0 - dot));
            cr = mix(cr, 229.0, dot);
            cg = mix(cg, 57.0, dot);
            cb = mix(cb, 53.0, dot);
            [cr as u8, cg as u8, cb as u8, (alpha * 255.0) as u8]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_size_and_colours() {
        let img = render(
            IconState {
                status: IconStatus::Connected,
                unread: false,
            },
            32,
        );
        assert_eq!(img.len(), 32 * 32 * 4);
        assert_eq!(img[3], 0, "corner is transparent");
        let centre_left = ((16 * 32 + 8) * 4) as usize;
        assert_eq!(
            &img[centre_left..centre_left + 3],
            &status_rgb(IconStatus::Connected)
        );
        let with_dot = render(
            IconState {
                status: IconStatus::Connected,
                unread: true,
            },
            32,
        );
        assert_ne!(img, with_dot);
    }
}
