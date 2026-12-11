// Slideshow transitions: how the previous and the new image are drawn while the slideshow
// changes images. The renderer draws the previous image, then the new one over it.
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Settings → Slideshow → Transition, in this order (the setting stores the index)
pub const NAMES: &[&str] = &["None", "Fade", "Slide left", "Slide right", "Slide up", "Slide down", "Zoom", "Wipe", "Random"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Fade,
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    Zoom,
    Wipe,
}

const KINDS: [Kind; 7] = [Kind::Fade, Kind::SlideLeft, Kind::SlideRight, Kind::SlideUp, Kind::SlideDown, Kind::Zoom, Kind::Wipe];

impl Kind {
    /// The transition for the setting's value; None: no transition. Random picks one each time.
    pub fn from_setting(index: usize) -> Option<Kind> {
        match index {
            0 => None,
            i if i <= KINDS.len() => Some(KINDS[i - 1]),
            _ => {
                let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
                Some(KINDS[(nanos as usize / 1000) % KINDS.len()])
            }
        }
    }

    fn seconds(self) -> f32 {
        match self {
            Kind::Fade => 0.4,
            _ => 0.6,
        }
    }
}

/// How each of the two images is drawn in one frame
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub previous: Draw,
    pub current: Draw,
    /// the new image is drawn only inside this rectangle (x, y, w, h in window pixels)
    pub clip: Option<[u32; 4]>,
    /// the previous image is drawn only inside this rectangle
    pub previous_clip: Option<[u32; 4]>,
    /// the images overlap: blend them with each other (their alphas add up to 1) instead of
    /// drawing the new one over the old one
    pub mix: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Draw {
    /// moved by this many window pixels
    pub shift: [f32; 2],
    /// scaled around the centre of the window
    pub scale: f32,
    pub alpha: f32,
}

const STILL: Draw = Draw { shift: [0.0, 0.0], scale: 1.0, alpha: 1.0 };

impl Frame {
    /// No transition: the new image as it is
    pub const NONE: Frame = Frame { previous: STILL, current: STILL, clip: None, previous_clip: None, mix: false };
}

impl Draw {
    /// The image rectangle (x0, y0, x1, y1) drawn this way in a window of this size
    pub fn apply(&self, r: [f32; 4], window: (f32, f32)) -> [f32; 4] {
        let (cx, cy) = (window.0 / 2.0, window.1 / 2.0);
        let s = self.scale;
        let [dx, dy] = self.shift;
        [(r[0] - cx) * s + cx + dx, (r[1] - cy) * s + cy + dy, (r[2] - cx) * s + cx + dx, (r[3] - cy) * s + cy + dy]
    }
}

pub struct Running {
    kind: Kind,
    start: Instant,
}

impl Running {
    pub fn start(kind: Kind) -> Running {
        Running { kind, start: Instant::now() }
    }

    /// Progress with the transition's easing: 0 at the start, 1 at the end
    pub fn eased(&self) -> f32 {
        ease((self.start.elapsed().as_secs_f32() / self.kind.seconds()).min(1.0))
    }

    /// The frame to draw now and whether the transition is over
    pub fn frame(&self, window: (f32, f32)) -> (Frame, bool) {
        let t = (self.start.elapsed().as_secs_f32() / self.kind.seconds()).min(1.0);
        (frame(self.kind, t, window), t >= 1.0)
    }
}

/// Smooth start and end
fn ease(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// The frame of a transition at progress t (0..1)
pub fn frame(kind: Kind, t: f32, (w, h): (f32, f32)) -> Frame {
    let e = ease(t.clamp(0.0, 1.0));
    // whole pixels, so the images stay sharp while they move
    // Each image keeps to its own side of the moving edge, so an old image larger than the new
    // window (another image size) never shows through transparent parts of the new one.
    let push = |dx: f32, dy: f32| {
        let (sx, sy) = ((dx * (1.0 - e)).round(), (dy * (1.0 - e)).round());
        let (wu, hu) = (w.max(0.0) as u32, h.max(0.0) as u32);
        // the part of the window the new image has moved into
        let x0 = sx.clamp(0.0, w) as u32;
        let x1 = (w + sx).clamp(0.0, w) as u32;
        let y0 = sy.clamp(0.0, h) as u32;
        let y1 = (h + sy).clamp(0.0, h) as u32;
        let previous_clip = if dx > 0.0 {
            [0, 0, x0, hu]
        } else if dx < 0.0 {
            [x1, 0, wu - x1, hu]
        } else if dy > 0.0 {
            [0, 0, wu, y0]
        } else {
            [0, y1, wu, hu - y1]
        };
        Frame {
            previous: Draw { shift: [(-dx * e).round(), (-dy * e).round()], ..STILL },
            current: Draw { shift: [sx, sy], ..STILL },
            clip: Some([x0, y0, x1 - x0, y1 - y0]),
            previous_clip: Some(previous_clip),
            mix: false,
        }
    };
    match kind {
        Kind::Fade => Frame { previous: Draw { alpha: 1.0 - e, ..STILL }, current: Draw { alpha: e, ..STILL }, mix: true, ..Frame::NONE },
        Kind::SlideLeft => push(w, 0.0),
        Kind::SlideRight => push(-w, 0.0),
        Kind::SlideUp => push(0.0, h),
        Kind::SlideDown => push(0.0, -h),
        Kind::Zoom => Frame {
            previous: Draw { scale: 1.0 + 0.15 * e, alpha: 1.0 - e, ..STILL },
            current: Draw { scale: 0.85 + 0.15 * e, alpha: e, ..STILL },
            mix: true,
            ..Frame::NONE
        },
        Kind::Wipe => {
            // the new image on the left of the edge, the old one on the right
            let edge = (w * e).round() as u32;
            let (w, h) = (w.max(0.0) as u32, h.max(0.0) as u32);
            Frame { clip: Some([0, 0, edge, h]), previous_clip: Some([edge, 0, w.saturating_sub(edge), h]), ..Frame::NONE }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions() {
        let win = (800.0, 600.0);
        for k in KINDS {
            // at the end the new image is in place and the old one gone or hidden
            let end = frame(k, 1.0, win);
            assert_eq!(end.current, STILL, "{k:?}");
            if let Some(c) = end.clip {
                assert_eq!(c, [0, 0, 800, 600]);
            }
        }
        // slide left: the new image comes in from the right, the old one leaves to the left
        let mid = frame(Kind::SlideLeft, 0.5, win);
        assert_eq!(mid.previous.shift, [-400.0, 0.0]);
        assert_eq!(mid.current.shift, [400.0, 0.0]);
        assert_eq!(frame(Kind::SlideDown, 0.0, win).current.shift, [0.0, -600.0]);
        // the two images keep to their own side of the edge
        for k in [Kind::SlideLeft, Kind::SlideRight, Kind::SlideUp, Kind::SlideDown] {
            for i in 0..=10 {
                let f = frame(k, i as f32 / 10.0, win);
                let (a, b) = (f.clip.unwrap(), f.previous_clip.unwrap());
                let overlap_x = a[0].max(b[0]) < (a[0] + a[2]).min(b[0] + b[2]);
                let overlap_y = a[1].max(b[1]) < (a[1] + a[3]).min(b[1] + b[3]);
                assert!(!(overlap_x && overlap_y), "{k:?} {i}: {a:?} {b:?}");
                assert_eq!(a[2] * a[3] + b[2] * b[3], 800 * 600, "{k:?} {i}");
            }
        }
        assert_eq!(STILL.apply([10.0, 20.0, 30.0, 40.0], win), [10.0, 20.0, 30.0, 40.0]);
        let z = Draw { scale: 2.0, ..STILL }.apply([300.0, 200.0, 500.0, 400.0], win);
        assert_eq!(z, [200.0, 100.0, 600.0, 500.0]);
        assert_eq!(Kind::from_setting(0), None);
        assert_eq!(Kind::from_setting(1), Some(Kind::Fade));
        assert_eq!(Kind::from_setting(7), Some(Kind::Wipe));
        assert!(Kind::from_setting(8).is_some());
        assert_eq!(NAMES.len(), KINDS.len() + 2);
    }
}
