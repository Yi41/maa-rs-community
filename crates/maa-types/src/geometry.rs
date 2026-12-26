use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Axis-aligned rectangle in pixels (`[x, y, w, h]` on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    /// MAA task files describe `roi` / `specificRect` on a 1280x720 baseline.
    pub const BASELINE_W: i32 = 1280;
    pub const BASELINE_H: i32 = 720;

    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn from_array(a: [i32; 4]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            w: a[2],
            h: a[3],
        }
    }

    pub const fn to_array(&self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }

    pub fn full(width: i32, height: i32) -> Self {
        Self::new(0, 0, width, height)
    }

    /// Scale a rect authored against the 1280x720 baseline to a real frame.
    pub fn scale_from_baseline(&self, frame_w: i32, frame_h: i32) -> Self {
        if frame_w == Self::BASELINE_W && frame_h == Self::BASELINE_H {
            return *self;
        }
        let sx = frame_w as f64 / Self::BASELINE_W as f64;
        let sy = frame_h as f64 / Self::BASELINE_H as f64;
        Self {
            x: (self.x as f64 * sx).round() as i32,
            y: (self.y as f64 * sy).round() as i32,
            w: (self.w as f64 * sx).round() as i32,
            h: (self.h as f64 * sy).round() as i32,
        }
    }

    /// Scale a baseline 1280x720 rect to a real frame and clamp to frame bounds.
    pub fn scale_from_baseline_clamped(&self, frame_w: i32, frame_h: i32) -> Option<Self> {
        if frame_w <= 0 || frame_h <= 0 {
            return None;
        }
        self.scale_from_baseline(frame_w, frame_h)
            .clamp_to(frame_w, frame_h)
    }

    /// Map a rect in frame pixel coordinates back to the 1280x720 baseline.
    pub fn scale_to_baseline(&self, frame_w: i32, frame_h: i32) -> Self {
        if frame_w <= 0
            || frame_h <= 0
            || (frame_w == Self::BASELINE_W && frame_h == Self::BASELINE_H)
        {
            return *self;
        }
        let sx = Self::BASELINE_W as f64 / frame_w as f64;
        let sy = Self::BASELINE_H as f64 / frame_h as f64;
        Self {
            x: (self.x as f64 * sx).round() as i32,
            y: (self.y as f64 * sy).round() as i32,
            w: (self.w as f64 * sx).round() as i32,
            h: (self.h as f64 * sy).round() as i32,
        }
    }

    /// Clamp to the frame bounds; returns `None` when the frame/rect is non-positive or empty.
    pub fn clamp_to(&self, frame_w: i32, frame_h: i32) -> Option<Self> {
        if frame_w <= 0 || frame_h <= 0 || self.w <= 0 || self.h <= 0 {
            return None;
        }
        let fw = i64::from(frame_w);
        let fh = i64::from(frame_h);
        let x1 = i64::from(self.x).clamp(0, fw);
        let y1 = i64::from(self.y).clamp(0, fh);
        let x2 = (i64::from(self.x) + i64::from(self.w)).clamp(0, fw);
        let y2 = (i64::from(self.y) + i64::from(self.h)).clamp(0, fh);
        if x2 <= x1 || y2 <= y1 {
            None
        } else {
            Some(Self::new(
                x1 as i32,
                y1 as i32,
                (x2 - x1) as i32,
                (y2 - y1) as i32,
            ))
        }
    }

    pub fn center(&self) -> (f64, f64) {
        (
            self.x as f64 + self.w as f64 / 2.0,
            self.y as f64 + self.h as f64 / 2.0,
        )
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        if self.w <= 0 || self.h <= 0 {
            return false;
        }
        let x = i64::from(x);
        let y = i64::from(y);
        let rx = i64::from(self.x);
        let ry = i64::from(self.y);
        x >= rx && x < rx + i64::from(self.w) && y >= ry && y < ry + i64::from(self.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_roundtrip_across_common_16_9_resolutions() {
        let base = Rect::new(560, 260, 200, 120);
        for (w, h) in [
            (1280, 720),
            (1600, 900),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
        ] {
            let scaled = base.scale_from_baseline_clamped(w, h).unwrap();
            let back = scaled.scale_to_baseline(w, h);
            assert_eq!(back, base, "roundtrip failed for {w}x{h}");
        }
    }

    #[test]
    fn clamp_to_guards_negative_dims_and_integer_overflow() {
        assert_eq!(Rect::new(0, 0, 10, 10).clamp_to(-100, 100), None);
        assert_eq!(Rect::new(0, 0, 10, 10).clamp_to(100, -1), None);
        assert_eq!(Rect::new(0, 0, 10, 10).clamp_to(0, 100), None);
        assert_eq!(Rect::new(10, 10, -5, 10).clamp_to(100, 100), None);
        assert_eq!(Rect::new(10, 10, 10, 0).clamp_to(100, 100), None);

        // Overflowing x + w / y + h must clamp cleanly without panic or wraparound.
        assert_eq!(
            Rect::new(50, 20, i32::MAX, i32::MAX).clamp_to(1280, 720),
            Some(Rect::new(50, 20, 1230, 700))
        );
        assert_eq!(Rect::new(i32::MAX, 0, 10, 10).clamp_to(1280, 720), None);
        assert!(!Rect::new(i32::MAX - 5, 0, 10, 10).contains(0, 0));
    }
}
