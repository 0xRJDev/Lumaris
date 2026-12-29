// Slideshow of tall images: an image taller than the window is shown at the scroll zoom from
// its top, waits a moment, scrolls down at a steady speed (easing in and out) and, at the
// bottom, the slideshow waits its usual time before the next image. Scrolling or dragging by
// hand pauses the automatic scrolling for a moment; it then goes on from there.
use crate::*;
use std::time::{Duration, Instant};

/// Pause at the top before scrolling starts
const HOLD_TOP: Duration = Duration::from_millis(1500);
/// After scrolling by hand, automatic scrolling resumes after this long
const RESUME_AFTER: Duration = Duration::from_secs(2);
/// Speeding up at the start and slowing down at the end, in seconds of full speed
const EASE: f64 = 0.6;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// waiting at the top until then
    Top(Instant),
    /// scrolling since then
    Scrolling(Instant),
    /// at the bottom: the slideshow timer runs
    Bottom,
}

#[derive(Debug)]
pub struct TallScroll {
    phase: Phase,
    last: Option<Instant>,
    /// paused by hand until then
    resume: Option<Instant>,
}

pub enum Tick {
    /// nothing to do now (see `deadline`)
    Idle,
    /// move the image up by this many window pixels; call again next frame
    Scroll(f64),
    /// just reached the bottom: start the slideshow timer
    Bottom,
}

impl TallScroll {
    pub fn new(now: Instant) -> TallScroll {
        TallScroll { phase: Phase::Top(now + HOLD_TOP), last: None, resume: None }
    }

    /// Still waiting at the top (the zoom may still be adjusted to the window)
    pub fn at_top(&self) -> bool {
        matches!(self.phase, Phase::Top(_))
    }

    /// For tests: top, scrolling, paused or bottom
    pub fn state(&self) -> &'static str {
        match (self.phase, self.resume.is_some()) {
            (_, true) => "paused",
            (Phase::Top(_), _) => "top",
            (Phase::Scrolling(_), _) => "scrolling",
            (Phase::Bottom, _) => "bottom",
        }
    }

    /// Scrolled or dragged by hand: pause, then go on from there (also back up from the bottom)
    pub fn user_moved(&mut self, now: Instant) {
        self.resume = Some(now + RESUME_AFTER);
        self.last = None;
        if self.phase == Phase::Bottom {
            self.phase = Phase::Scrolling(now);
        }
    }

    /// When something happens next without a frame being drawn (None: nothing, or every frame)
    pub fn deadline(&self) -> Option<Instant> {
        if let Some(r) = self.resume {
            return Some(r);
        }
        match self.phase {
            Phase::Top(t) => Some(t),
            _ => None,
        }
    }

    /// `speed`: window pixels per second; `remaining`: how far the bottom edge is below the window
    pub fn tick(&mut self, now: Instant, speed: f64, remaining: f64) -> Tick {
        if let Some(r) = self.resume {
            if now < r {
                return Tick::Idle;
            }
            self.resume = None;
            self.last = None;
            if let Phase::Scrolling(_) = self.phase {
                self.phase = Phase::Scrolling(now); // ease in again
            }
        }
        match self.phase {
            Phase::Top(t) if now >= t => {
                self.phase = Phase::Scrolling(now);
                self.last = Some(now);
                Tick::Scroll(0.0)
            }
            Phase::Top(_) | Phase::Bottom => Tick::Idle,
            Phase::Scrolling(start) => {
                if remaining <= 0.5 {
                    self.phase = Phase::Bottom;
                    self.last = None;
                    return Tick::Bottom;
                }
                let last = self.last.replace(now).unwrap_or(now);
                let dt = (now - last).as_secs_f64().min(0.1);
                let ease_in = ((now - start).as_secs_f64() / EASE).min(1.0);
                let ease_out = (remaining / (speed * EASE)).clamp(0.1, 1.0);
                let v = speed * ease_in.max(0.05) * ease_out;
                Tick::Scroll((v * dt).min(remaining))
            }
        }
    }
}

impl App {
    /// The scroll zoom for the current image in a window of `win` pixels, if it is tall there
    fn tall_zoom(&self, win: (f64, f64)) -> Option<f64> {
        let (iw, ih) = self.view.image_size();
        // strips, not pages: only images much taller than wide
        if ih < iw * settings::current().number("TallScrollShape") {
            return None;
        }
        let z = (settings::current().number("TallScrollZoom") / 100.0).min(win.0 / iw);
        (ih * z > win.1 + 1.0).then_some(z)
    }

    /// In a slideshow: scrolls the current image if it is tall (called when it is shown)
    pub(crate) fn setup_tall_scroll(&mut self) {
        self.tall = None;
        if self.slideshow.is_none() || self.current.is_none() || !settings::current().bool("TallScroll") {
            return;
        }
        let z = if self.windowed().is_some() {
            // the window as large as it may be: as wide as the image at the scroll zoom, full height
            let (mw, mh) = self.max_client_size_now();
            let Some(z) = self.tall_zoom((mw, mh)) else { return };
            let (iw, _) = self.view.image_size();
            let size = PhysicalSize::new(((iw * z).round() as u32).max(MIN_WINDOW.0), mh.floor() as u32);
            let now = self.window.as_ref().map(|w| w.inner_size()).unwrap_or(size);
            let time = settings::current().number("WindowResizeTime");
            if time > 0.0 && now != size {
                self.window_resize = Some((now, size, Instant::now(), time));
            } else {
                self.window_resize = None;
                self.apply_window_size(size);
            }
            z
        } else {
            let Some(s) = self.window.as_ref().map(|w| w.inner_size()) else { return };
            let Some(z) = self.tall_zoom((s.width as f64, s.height as f64)) else { return };
            z
        };
        self.view.show_top(z);
        self.zoom_in_place = true; // the window keeps its size
        self.followed_zoom = z;
        self.tall = Some(scroll::TallScroll::new(Instant::now()));
        self.next_slide = None; // the slideshow waits until the bottom is reached
        self.redraw();
    }

    /// The window changed size (full screen, the window growing for the image)
    pub(crate) fn tall_scroll_resized(&mut self, w: u32, h: u32) {
        match &self.tall {
            Some(t) if t.at_top() => {
                if let Some(z) = self.tall_zoom((w as f64, h as f64)) {
                    self.view.show_top(z);
                    self.followed_zoom = z;
                } else if self.windowed().is_none() {
                    // not tall in this window after all
                    self.tall = None;
                    self.view.fit();
                    self.followed_zoom = self.view.zoom;
                    self.next_slide = self.slideshow.map(|d| Instant::now() + d);
                }
            }
            Some(_) => {}
            // a slideshow just went full screen: the image may be tall there
            None if self.slideshow.is_some() && self.view.is_fit() && self.windowed().is_none() => self.setup_tall_scroll(),
            None => {}
        }
    }

    /// Before drawing a frame: moves a tall image on
    pub(crate) fn step_tall_scroll(&mut self) {
        let Some(t) = self.tall.as_mut() else { return };
        let win = self.window.as_ref().map(|w| w.inner_size()).map(|s| s.height as f64).unwrap_or(1.0);
        let speed = settings::current().number("TallScrollSpeed") * win / 60.0;
        let remaining = (self.view.image_rect()[3] as f64 - win).max(0.0);
        match t.tick(Instant::now(), speed, remaining) {
            scroll::Tick::Scroll(d) => {
                self.view.pan(0.0, -d);
                self.redraw();
            }
            scroll::Tick::Bottom => self.next_slide = self.slideshow.map(|d| Instant::now() + d),
            scroll::Tick::Idle => {}
        }
    }

    /// Scrolling by hand (wheel, drag): pauses the automatic scrolling. With the wheel, true
    /// when it was taken (it scrolls instead of zooming while a tall image scrolls).
    pub(crate) fn tall_scroll_by_hand(&mut self, wheel_steps: f64) -> bool {
        let Some(t) = self.tall.as_mut() else { return false };
        t.user_moved(Instant::now());
        self.next_slide = None;
        if wheel_steps != 0.0 {
            let h = self.window.as_ref().map(|w| w.inner_size().height as f64).unwrap_or(600.0);
            self.view.pan(0.0, wheel_steps * h * 0.15);
            self.redraw();
        }
        true
    }

    /// Up / Down while a tall image scrolls: faster / slower (saved as the setting)
    pub(crate) fn tall_scroll_speed(&mut self, faster: bool) -> bool {
        if self.tall.is_none() {
            return false;
        }
        let mut s = settings::current().clone();
        let i = settings::index("TallScrollSpeed");
        let v = s.number("TallScrollSpeed");
        let v = if faster { v + 0.5 } else { v - 0.5 }.clamp(0.5, 30.0);
        s.set(i, settings::Value::Number(v));
        self.change_settings(s);
        self.message(format!("Scroll speed: {v} screens per minute"));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates 60 frames per second until the bottom: holds at the top, scrolls the whole
    /// way at about the speed asked, stops exactly at the bottom.
    #[test]
    fn scrolls_to_the_bottom() {
        let t0 = Instant::now();
        let mut s = TallScroll::new(t0);
        let (speed, mut remaining) = (100.0, 1000.0);
        let mut frame = 0;
        let mut first_move = None;
        let reached = loop {
            frame += 1;
            let now = t0 + Duration::from_micros(frame * 16_667);
            match s.tick(now, speed, remaining) {
                Tick::Scroll(d) => {
                    if d > 0.0 && first_move.is_none() {
                        first_move = Some(now - t0);
                    }
                    remaining -= d;
                }
                Tick::Bottom => break now - t0,
                Tick::Idle => {}
            }
            assert!(frame < 100_000);
        };
        let first = first_move.unwrap();
        assert!(first >= HOLD_TOP && first < HOLD_TOP + Duration::from_millis(50), "{first:?}");
        assert!(remaining.abs() < 0.6, "{remaining}");
        // 1000 px at 100 px/s: 10 s plus the easing
        let scroll = (reached - first).as_secs_f64();
        assert!((10.0..12.5).contains(&scroll), "{scroll}");
    }

    #[test]
    fn hand_scrolling_pauses() {
        let t0 = Instant::now();
        let mut s = TallScroll::new(t0);
        let t1 = t0 + HOLD_TOP + Duration::from_secs(1);
        s.tick(t0 + HOLD_TOP, 100.0, 500.0);
        s.user_moved(t1);
        assert!(matches!(s.tick(t1 + Duration::from_millis(500), 100.0, 500.0), Tick::Idle));
        assert_eq!(s.deadline(), Some(t1 + RESUME_AFTER));
        let after = t1 + RESUME_AFTER + Duration::from_millis(10);
        assert!(matches!(s.tick(after, 100.0, 500.0), Tick::Scroll(_)));
    }
}
