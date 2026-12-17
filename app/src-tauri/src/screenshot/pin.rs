//! 钉图只调整调用者自己的窗口，不向 WebView 暴露任意目标或绝对屏幕坐标。

use super::{Frames, ScreenshotState, issue, not_ready};
use crate::error::IpcError;
use orava_platform::screenshot::ScreenRect;
use tauri::{Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewWindow};

const MAX_EDGE: u32 = 4096;
const MAX_STEP: i16 = 80;
const MAX_NUDGE: i16 = 10;

#[derive(Clone, Copy)]
pub(super) struct Change {
    // None 仅移动，0 复位，其他值按原始物理像素的百分比增减。
    pub step: Option<i16>,
    pub anchor: (f64, f64),
    pub shift: (i16, i16),
}

impl Change {
    fn validate(self) -> Result<Self, IpcError> {
        if self
            .step
            .is_some_and(|s| !(-MAX_STEP..=MAX_STEP).contains(&s))
            || ![self.anchor.0, self.anchor.1]
                .iter()
                .all(|v| (0.0..=1.0).contains(v))
            || ![self.shift.0, self.shift.1]
                .iter()
                .all(|v| (-MAX_NUDGE..=MAX_NUDGE).contains(v))
        {
            return Err(IpcError::InvalidArgument(
                "screenshot_invalid_geometry".into(),
            ));
        }
        Ok(self)
    }
}

fn image(frames: &Frames, label: &str, id: &str) -> Result<ScreenRect, IpcError> {
    frames
        .pins
        .get(label)
        .filter(|frame| {
            frame.id == id && frame.ready && label.strip_prefix("screenshot_pin_") == Some(id)
        })
        .map(|frame| frame.rect)
        .ok_or_else(not_ready)
}

fn failed() -> IpcError {
    issue("screenshot_window_failed")
}

#[derive(Clone, Copy)]
struct WorkArea {
    rect: ScreenRect,
    minimum: u32,
}

impl WorkArea {
    fn from_monitor(monitor: Monitor) -> Result<Self, IpcError> {
        let area = monitor.work_area();
        if area.size.width == 0 || area.size.height == 0 {
            return Err(failed());
        }
        Ok(Self {
            rect: ScreenRect {
                x: area.position.x,
                y: area.position.y,
                width: area.size.width,
                height: area.size.height,
            },
            // 允许显示关闭键，较小的图和极细长的条形图保留最小操作区。
            minimum: (46.0 * monitor.scale_factor()).ceil().clamp(46.0, 368.0) as u32,
        })
    }

    fn size(self, source: ScreenRect, scale: f64) -> (u32, u32) {
        let fit = scale
            .min(4.0)
            .min(f64::from(self.rect.width.min(MAX_EDGE)) / f64::from(source.width))
            .min(f64::from(self.rect.height.min(MAX_EDGE)) / f64::from(source.height))
            .max(0.0);
        let side = |length: u32, edge: u32| {
            ((f64::from(length) * fit).round() as u32)
                .max(self.minimum)
                .min(edge)
        };
        (
            side(source.width, self.rect.width),
            side(source.height, self.rect.height),
        )
    }

    fn adjusted(self, src: ScreenRect, old: ScreenRect, change: Change) -> ScreenRect {
        let current = (f64::from(old.width) / f64::from(src.width))
            .min(f64::from(old.height) / f64::from(src.height));
        let (width, height) = match change.step {
            None => (
                old.width.min(self.rect.width),
                old.height.min(self.rect.height),
            ),
            Some(0) => self.size(src, 1.0),
            Some(step) => self.size(src, current + f64::from(step) / 100.0),
        };
        let axis = |origin: i32, before: u32, after: u32, anchor: f64, nudge: i16| {
            let offset = (f64::from(before) - f64::from(after)) * anchor;
            origin
                .saturating_add(offset.round() as i32)
                .saturating_add(i32::from(nudge))
        };
        self.inside(ScreenRect {
            x: axis(old.x, old.width, width, change.anchor.0, change.shift.0),
            y: axis(old.y, old.height, height, change.anchor.1, change.shift.1),
            width,
            height,
        })
    }

    fn inside(self, rect: ScreenRect) -> ScreenRect {
        let start = |pos: i32, low: i32, available: u32, size: u32| {
            let high = low.saturating_add_unsigned(available.saturating_sub(size));
            pos.clamp(low, high)
        };
        ScreenRect {
            x: start(rect.x, self.rect.x, self.rect.width, rect.width),
            y: start(rect.y, self.rect.y, self.rect.height, rect.height),
            ..rect
        }
    }
}

pub(super) fn initialize(window: &WebviewWindow, source: ScreenRect) -> Result<(), IpcError> {
    let anchor = PhysicalPosition::new(source.x.saturating_add(48), source.y.saturating_add(48));
    let monitor = window
        .monitor_from_point(f64::from(anchor.x), f64::from(anchor.y))
        .map_err(|_| failed())?
        .ok_or_else(failed)?;
    let area = WorkArea::from_monitor(monitor)?;
    let scale = (960.0 / f64::from(source.width))
        .min(640.0 / f64::from(source.height))
        .min(1.0);
    let (width, height) = area.size(source, scale);
    let frame = area.inside(ScreenRect {
        x: anchor.x,
        y: anchor.y,
        width,
        height,
    });
    let position = PhysicalPosition::new(frame.x, frame.y);
    // 跨屏首次移动可能让系统按目标屏幕 DPI 重算窗口尺寸。
    window
        .set_position(position)
        .and_then(|_| window.set_size(PhysicalSize::new(width, height)))
        .and_then(|_| window.set_position(position))
        .map_err(|_| failed())
}

pub(super) fn transform(window: &WebviewWindow, id: &str, change: Change) -> Result<(), IpcError> {
    let change = change.validate()?;
    let source = image(
        &window.state::<ScreenshotState>().frames(),
        window.label(),
        id,
    )?;
    // 查询窗口几何前先释放会话锁，不在持锁时等待 UI 线程。
    let monitor = window
        .current_monitor()
        .map_err(|_| failed())?
        .ok_or_else(failed)?;
    let area = WorkArea::from_monitor(monitor)?;
    let origin = window.outer_position().map_err(|_| failed())?;
    let size = window.inner_size().map_err(|_| failed())?;
    let old = ScreenRect {
        x: origin.x,
        y: origin.y,
        width: size.width,
        height: size.height,
    };
    let next = area.adjusted(source, old, change);
    if (old.width, old.height) != (next.width, next.height) {
        window
            .set_size(PhysicalSize::new(next.width, next.height))
            .map_err(|_| failed())?;
    }
    if (old.x, old.y) != (next.x, next.y) {
        window
            .set_position(PhysicalPosition::new(next.x, next.y))
            .map_err(|_| failed())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screenshot::Frame;
    use std::sync::Arc;

    const SRC: ScreenRect = ScreenRect {
        x: -1500,
        y: 140,
        width: 640,
        height: 360,
    };
    const AREA: WorkArea = WorkArea {
        rect: ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1040,
        },
        minimum: 46,
    };
    const ZOOM: Change = Change {
        step: Some(10),
        anchor: (0.25, 0.75),
        shift: (0, 0),
    };

    #[test]
    fn exact_ready_pin_owns_geometry() {
        let mut frames = Frames::default();
        frames.pins.insert(
            "screenshot_pin_a".to_owned(),
            Frame {
                id: "a".to_owned(),
                rect: SRC,
                initial_selection: None,
                image: Arc::from([]),
                expires: None,
                ready: false,
                finishing: false,
                overlay_prepared: false,
            },
        );
        assert!(image(&frames, "screenshot_pin_a", "a").is_err());
        frames.pins.get_mut("screenshot_pin_a").unwrap().ready = true;
        assert_eq!(image(&frames, "screenshot_pin_a", "a").unwrap(), SRC);
        for (owner, id) in [
            ("settings", "a"),
            ("screenshot_a", "a"),
            ("screenshot_pin_b", "a"),
            ("screenshot_pin_a", "b"),
        ] {
            assert!(image(&frames, owner, id).is_err());
        }
    }

    #[test]
    fn anchored_zoom_reverses_without_drift() {
        let next = AREA.adjusted(SRC, SRC, ZOOM);
        assert_eq!(
            (next.x, next.y, next.width, next.height),
            (-1516, 113, 704, 396)
        );
        assert_eq!(
            AREA.adjusted(
                SRC,
                next,
                Change {
                    step: Some(-10),
                    ..ZOOM
                }
            ),
            SRC
        );
        assert_eq!(
            AREA.adjusted(
                SRC,
                next,
                Change {
                    step: Some(0),
                    ..ZOOM
                }
            ),
            SRC
        );
        let fine = AREA.adjusted(
            SRC,
            SRC,
            Change {
                step: Some(1),
                ..ZOOM
            },
        );
        assert_eq!((fine.width, fine.height), (646, 364));
    }

    #[test]
    fn keyboard_moves_only_and_zoom_stays_in_work_area() {
        let next = AREA.adjusted(
            SRC,
            SRC,
            Change {
                step: None,
                shift: (1, -1),
                ..ZOOM
            },
        );
        assert_eq!(
            next,
            ScreenRect {
                x: -1499,
                y: 139,
                ..SRC
            }
        );
        let mut old = SRC;
        for step in [80, 80, 80, 80, 80, -80, -80, -80, -80, -80] {
            old = AREA.adjusted(
                SRC,
                old,
                Change {
                    step: Some(step),
                    ..ZOOM
                },
            );
            assert!(old.x >= -1920 && old.x + old.width as i32 <= 0);
            assert!(old.y >= 0 && old.y + old.height as i32 <= 1040);
            assert!(old.width >= AREA.minimum && old.height >= AREA.minimum);
        }
        let large = ScreenRect {
            width: 8192,
            height: 2048,
            ..SRC
        };
        let fit = AREA.adjusted(
            large,
            SRC,
            Change {
                step: Some(0),
                ..ZOOM
            },
        );
        assert_eq!((fit.width, fit.height), (1920, 480));
    }

    #[test]
    fn rejects_unbounded_or_non_finite_input() {
        for anchor in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            assert!(
                Change {
                    anchor: (anchor, 0.5),
                    ..ZOOM
                }
                .validate()
                .is_err()
            );
        }
        for step in [-81, 81, i16::MIN] {
            assert!(
                Change {
                    step: Some(step),
                    ..ZOOM
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            Change {
                shift: (11, 0),
                ..ZOOM
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn thin_pins_and_tiny_work_areas_remain_bounded() {
        for (w, h) in [(1, 1), (8192, 1), (1, 8192), (4096, 4096), (4000, 3000)] {
            let source = ScreenRect {
                width: w,
                height: h,
                ..SRC
            };
            for minimum in [46, 69, 92, 184] {
                for (width, height) in [(40, 40), (640, 480), (7680, 4320)] {
                    let work = WorkArea {
                        rect: ScreenRect {
                            width,
                            height,
                            ..AREA.rect
                        },
                        minimum,
                    };
                    for step in [-80, 0, 80] {
                        let actual = work.adjusted(
                            source,
                            SRC,
                            Change {
                                step: Some(step),
                                ..ZOOM
                            },
                        );
                        assert!((minimum.min(width)..=width.min(MAX_EDGE)).contains(&actual.width));
                        assert!(
                            (minimum.min(height)..=height.min(MAX_EDGE)).contains(&actual.height)
                        );
                        assert!(actual.x >= work.rect.x && actual.y >= work.rect.y);
                        assert!(actual.x + actual.width as i32 <= work.rect.x + width as i32);
                        assert!(actual.y + actual.height as i32 <= work.rect.y + height as i32);
                    }
                }
            }
        }
    }
}
