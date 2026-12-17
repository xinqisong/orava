//! 位置和工作区均使用物理像素，缩放只作用于逻辑尺寸。
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub left: i32,
    pub right: i32,
    pub work: [i32; 4],
    pub scale: f64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub anchor: f64,
}

pub fn outer(screens: &[Screen], left: bool) -> Option<Screen> {
    screens.iter().copied().min_by_key(|s| {
        if left {
            i64::from(s.left)
        } else {
            -i64::from(s.right)
        }
    })
}

pub fn place(s: Screen, left: bool, pct: u8, minimal: bool, expanded: bool) -> Placement {
    let [l, t, r, b] = s.work;
    let (w, h) = if expanded {
        (384., 480.)
    } else if minimal {
        (12., 80.)
    } else {
        (22., 52.)
    };
    let width = ((w * s.scale).round() as i32).min(r - l);
    let height = ((h * s.scale).round() as i32).min(b - t);
    let center = t + ((b - t) as f64 * f64::from(pct.clamp(15, 85)) / 100.).round() as i32;
    let y = (center - height / 2).clamp(t, b - height);
    Placement {
        x: if left { l } else { r - width },
        y,
        width,
        height,
        anchor: f64::from(center - y) / s.scale,
    }
}

pub fn fullscreen([l, t, r, b]: [i32; 4], [x, y, end, bottom]: [i32; 4], shell: bool) -> bool {
    !shell && end > x && bottom > y && l <= x && t <= y && r >= end && b >= bottom
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outer_edges_and_anchor() {
        let a = Screen {
            left: -1600,
            right: 0,
            work: [-1600, -100, 0, 900],
            scale: 1.5,
        };
        let b = Screen {
            left: 0,
            right: 1920,
            work: [0, 0, 1920, 1040],
            scale: 1.,
        };
        let c = Screen {
            work: [0, -960, 1920, 0],
            ..b
        };
        for screens in [&[a, b, c][..], &[a, b], &[b, c], &[b]] {
            let left = outer(screens, true).unwrap();
            let right = outer(screens, false).unwrap();
            assert_eq!(left.left, screens[0].left);
            assert_eq!(right.right, 1920);
            assert_eq!(place(right, false, 50, true, false).x, 1908);
        }
        for (pct, y) in [(0, 50), (15, 50), (50, 400), (85, 750), (99, 750)] {
            for open in [false, true] {
                let p = place(a, true, pct, false, open);
                assert_eq!(p.x, -1600);
                assert_eq!(p.width, if open { 576 } else { 33 });
                assert_eq!(p.y + (p.anchor * a.scale).round() as i32, y);
                assert!(p.y >= -100 && p.y + p.height <= 900);
            }
        }
    }
    #[test]
    fn ignores_shell_and_maximized() {
        let m = [-100, 0, 0, 100];
        assert!(fullscreen(m, m, false));
        assert!(!fullscreen(m, m, true));
        assert!(!fullscreen([-108, -8, 8, 90], m, false));
    }
}
