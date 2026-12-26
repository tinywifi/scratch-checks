use std::marker::PhantomData;

#[cfg(any(windows, target_os = "macos", test))]
use std::{
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc::{self, TryRecvError},
    thread,
    time::{Duration, Instant},
};

/// Physical pixels. Windows measures the whole desktop in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Physical {}

/// Logical pixels: a point on macOS, 1/96 inch on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logical {}

pub trait Unit: Copy {
    /// How many of these make one logical pixel on a monitor of that scale.
    fn per_logical(scale: f64) -> f64;
}

impl Unit for Physical {
    fn per_logical(scale: f64) -> f64 {
        scale
    }
}

impl Unit for Logical {
    fn per_logical(_: f64) -> f64 {
        1.0
    }
}

/// Desktop coordinates. The origin is the top left corner of the main
/// monitor and y grows downwards on both systems, so monitors to the left of
/// it or above it have negative coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point<U> {
    pub x: f64,
    pub y: f64,
    unit: PhantomData<U>,
}

/// `x` and `y` are the top left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect<U> {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    unit: PhantomData<U>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size<U> {
    pub width: f64,
    pub height: f64,
    unit: PhantomData<U>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor<U> {
    /// Stays the same when the monitor is unplugged and comes back.
    pub name: String,
    pub area: Rect<U>,
    /// The area without the taskbar, or without the menu bar and the Dock.
    pub work: Rect<U>,
    /// Physical pixels per logical pixel.
    pub scale: f64,
}

impl<U> Point<U> {
    pub fn new(x: f64, y: f64) -> Point<U> {
        Point {
            x,
            y,
            unit: PhantomData,
        }
    }
}

impl<U> Size<U> {
    pub fn new(width: f64, height: f64) -> Size<U> {
        Size {
            width,
            height,
            unit: PhantomData,
        }
    }
}

impl<U> Rect<U> {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Rect<U> {
        Rect {
            x,
            y,
            width,
            height,
            unit: PhantomData,
        }
    }

    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    fn middle(&self) -> Point<U> {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    // The right and bottom edges belong to the next monitor.
    fn contains(&self, x: f64, y: f64) -> bool {
        (self.x..self.right()).contains(&x) && (self.y..self.bottom()).contains(&y)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Anchor<'a, U> {
    /// Under the line the caret is in, or above it, without covering it.
    Caret(Rect<U>),
    Pointer(Point<U>),
    /// The middle of the monitor this point is on.
    Centre(Point<U>),
    /// Where the window last was on the monitor this point is on, or its
    /// middle if it has not been there.
    Last(&'a [LastPlace], Point<U>),
}

/// What to save when the window closes, one for each monitor it has been on.
#[derive(Debug, Clone, PartialEq)]
pub struct LastPlace {
    /// The `name` of the monitor.
    pub monitor: String,
    /// The top left corner of the window, counted from that of the monitor's
    /// work area, so it still fits after the monitors are rearranged.
    pub corner: Point<Logical>,
}

impl LastPlace {
    /// `None` only without a monitor.
    pub fn of<U: Unit>(monitors: &[Monitor<U>], window: Rect<U>) -> Option<LastPlace> {
        let monitor = monitor_at(monitors, window.middle())?;
        let unit = U::per_logical(monitor.scale);
        Some(LastPlace {
            monitor: monitor.name.clone(),
            corner: Point::new(
                (window.x - monitor.work.x) / unit,
                (window.y - monitor.work.y) / unit,
            ),
        })
    }
}

/// Where to open a window that would like to be `wanted` in size but can be
/// used down to `least`. The result includes the window frame, if there is
/// one, and is always within the work area of one monitor. That comes before
/// `least`, and both come before keeping clear of the caret. `None` only
/// without a monitor.
pub fn open_at<U: Unit>(
    monitors: &[Monitor<U>],
    anchor: Anchor<'_, U>,
    wanted: Size<Logical>,
    least: Size<Logical>,
) -> Option<Rect<U>> {
    let near = match anchor {
        Anchor::Caret(line) => line.middle(),
        Anchor::Pointer(point) | Anchor::Centre(point) | Anchor::Last(_, point) => point,
    };
    let monitor = monitor_at(monitors, near)?;
    let work = monitor.work;
    let unit = U::per_logical(monitor.scale);
    let fitted = |size: Size<Logical>| {
        Size::new(
            (size.width.max(least.width) * unit).round().min(work.width),
            (size.height.max(least.height) * unit)
                .round()
                .min(work.height),
        )
    };
    let size = fitted(wanted);
    let corner = match anchor {
        Anchor::Caret(line) => return Some(clear_of(line, work, size, fitted(least))),
        Anchor::Pointer(pointer) => Some(pointer),
        Anchor::Centre(_) => None,
        Anchor::Last(places, _) => places
            .iter()
            .find(|place| place.monitor == monitor.name)
            .map(|place| {
                Point::new(
                    work.x + place.corner.x * unit,
                    work.y + place.corner.y * unit,
                )
            }),
    };
    let corner = corner.unwrap_or_else(|| {
        Point::new(
            work.x + (work.width - size.width) / 2.0,
            work.y + (work.height - size.height) / 2.0,
        )
    });
    Some(on_work_area(corner, size, work))
}

// Saved places and screens change, so a point can be outside every monitor.
fn monitor_at<U>(monitors: &[Monitor<U>], point: Point<U>) -> Option<&Monitor<U>> {
    let distance = |monitor: &Monitor<U>| {
        let area = &monitor.area;
        let x = point.x - keep(point.x, area.x, area.right());
        let y = point.y - keep(point.y, area.y, area.bottom());
        x.hypot(y)
    };
    // A full-width bar can leave a small screen with no room at all.
    let usable = || {
        let roomy = |monitor: &&Monitor<U>| monitor.work.width > 0.0 && monitor.work.height > 0.0;
        monitors.iter().filter(roomy)
    };
    usable()
        .find(|monitor| monitor.area.contains(point.x, point.y))
        .or_else(|| usable().min_by(|a, b| distance(a).total_cmp(&distance(b))))
}

fn on_work_area<U>(corner: Point<U>, size: Size<U>, work: Rect<U>) -> Rect<U> {
    Rect::new(
        keep(corner.x.round(), work.x, work.right() - size.width),
        keep(corner.y.round(), work.y, work.bottom() - size.height),
        size.width,
        size.height,
    )
}

fn clear_of<U: Copy>(line: Rect<U>, work: Rect<U>, size: Size<U>, least: Size<U>) -> Rect<U> {
    let mut window = on_work_area(Point::new(line.x, line.y), size, work);
    let across = (work.x, work.right());
    let down = (work.y, work.bottom());
    if let Some((y, height)) = beside((line.y, line.bottom()), down, size.height, least.height) {
        (window.y, window.height) = (y, height);
    } else if let Some((x, width)) = beside((line.x, line.right()), across, size.width, least.width)
    {
        (window.x, window.width) = (x, width);
    }
    window
}

/// Start and length of the window after `taken`, or before it if only that
/// has room for `wanted`, or else on the larger side with what is there.
fn beside(taken: (f64, f64), room: (f64, f64), wanted: f64, least: f64) -> Option<(f64, f64)> {
    let start = keep(taken.0.floor(), room.0, room.1);
    let end = keep(taken.1.ceil(), room.0, room.1);
    let (before, after) = (start - room.0, room.1 - end);
    if wanted <= after || (after >= before && after >= least) {
        Some((end, wanted.min(after)))
    } else if before >= least {
        let length = wanted.min(before);
        Some((start - length, length))
    } else {
        None
    }
}

// Unlike `clamp` this takes NaN, which a settings file can contain, and
// limits that crossed through rounding.
fn keep(value: f64, low: f64, high: f64) -> f64 {
    value.min(high).max(low)
}

/// Some apps report a caret that is empty, or far outside every monitor.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn believable<U: Copy>(monitors: &[Monitor<U>], caret: Rect<U>) -> Option<Rect<U>> {
    let fits = |monitor: &Monitor<U>| {
        monitor.area.contains(caret.x, caret.y)
            && (0.0..=monitor.area.width).contains(&caret.width)
            && caret.height > 0.0
            && caret.height <= monitor.area.height
    };
    monitors.iter().any(fits).then_some(caret)
}

/// macOS counts y upwards from the bottom of the main screen, which is
/// `main_height` tall.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn from_bottom_left(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    main_height: f64,
) -> Rect<Logical> {
    Rect::new(x, main_height - (y + height), width, height)
}

/// How long another app may take to say where its caret is. The rest of the
/// 30 ms is for our own calls and for waking up late. On macOS the app is asked
/// for its window before that, with the same limit.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) const PATIENCE: Duration = Duration::from_millis(20);

/// Asks another app something on a separate thread, because a hung app may
/// never answer. While one question is open, no other is asked.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) struct Asking(AtomicBool);

#[cfg(any(windows, target_os = "macos", test))]
impl Asking {
    pub(crate) const fn new() -> Asking {
        Asking(AtomicBool::new(false))
    }

    pub(crate) fn ask<T: Send + 'static>(
        &'static self,
        deadline: Instant,
        question: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        if self.0.swap(true, Ordering::Acquire) {
            return None;
        }
        let asked = Asked(&self.0);
        let (sender, answer) = mpsc::channel();
        let thread = thread::Builder::new().spawn(move || {
            let found = question();
            // First, so that the caller can ask again as soon as it has the answer.
            drop(asked);
            let _ = sender.send(found);
        });
        thread.ok()?;
        // A wait with a timeout is rounded up to the 15.6 ms clock tick on
        // Windows, while a sleep uses a finer timer.
        loop {
            match answer.try_recv() {
                Ok(found) => return found,
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) if Instant::now() >= deadline => return None,
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(1)),
            }
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
struct Asked(&'static AtomicBool);

#[cfg(any(windows, target_os = "macos", test))]
impl Drop for Asked {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen<U>(name: &str, area: Rect<U>, work: Rect<U>, scale: f64) -> Monitor<U> {
        Monitor {
            name: name.into(),
            area,
            work,
            scale,
        }
    }

    // A main monitor with the taskbar at the bottom, and a larger one to the
    // left of it and higher up, with the taskbar on its left.
    fn two_monitors() -> Vec<Monitor<Physical>> {
        vec![
            screen(
                "main",
                Rect::new(0.0, 0.0, 1920.0, 1080.0),
                Rect::new(0.0, 0.0, 1920.0, 1032.0),
                1.0,
            ),
            screen(
                "left",
                Rect::new(-3840.0, -600.0, 3840.0, 2160.0),
                Rect::new(-3744.0, -600.0, 3744.0, 2160.0),
                2.0,
            ),
        ]
    }

    const WANTED: Size<Logical> = Size {
        width: 760.0,
        height: 480.0,
        unit: PhantomData,
    };
    const LEAST: Size<Logical> = Size {
        width: 420.0,
        height: 260.0,
        unit: PhantomData,
    };

    fn open(anchor: Anchor<'_, Physical>) -> Rect<Physical> {
        open_at(&two_monitors(), anchor, WANTED, LEAST).unwrap()
    }

    #[test]
    fn opens_right_under_the_caret_line() {
        let line = Rect::new(300.0, 200.0, 1.0, 18.0);
        assert_eq!(
            open(Anchor::Caret(line)),
            Rect::new(300.0, 218.0, 760.0, 480.0)
        );
    }

    #[test]
    fn opens_above_the_line_when_there_is_no_room_under_it() {
        let line = Rect::new(1800.0, 900.0, 1.0, 18.0);
        assert_eq!(
            open(Anchor::Caret(line)),
            Rect::new(1160.0, 420.0, 760.0, 480.0)
        );
    }

    #[test]
    fn shrinks_to_the_taller_side_when_neither_has_room() {
        let low = Size::new(760.0, 700.0);
        let monitors = two_monitors();
        let at = |y| {
            let line = Anchor::Caret(Rect::new(100.0, y, 1.0, 20.0));
            open_at(&monitors, line, low, LEAST).unwrap()
        };
        assert_eq!(at(400.0), Rect::new(100.0, 420.0, 760.0, 612.0));
        assert_eq!(at(600.0), Rect::new(100.0, 0.0, 760.0, 600.0));
    }

    #[test]
    fn moves_beside_a_caret_that_leaves_no_room_above_or_under() {
        let monitors = two_monitors();
        let at = |x| {
            let tall = Anchor::Caret(Rect::new(x, 200.0, 40.0, 700.0));
            open_at(&monitors, tall, WANTED, LEAST).unwrap()
        };
        assert_eq!(at(500.0), Rect::new(540.0, 200.0, 760.0, 480.0));
        assert_eq!(at(1500.0), Rect::new(740.0, 200.0, 760.0, 480.0));
    }

    #[test]
    fn a_caret_behind_the_taskbar_still_has_the_window_on_the_work_area() {
        let line = Rect::new(80.0, 1050.0, 1.0, 16.0);
        assert_eq!(
            open(Anchor::Caret(line)),
            Rect::new(80.0, 552.0, 760.0, 480.0)
        );
    }

    #[test]
    fn the_scale_of_the_monitor_it_opens_on_counts() {
        let line = Rect::new(-3000.0, -500.0, 2.0, 36.0);
        assert_eq!(
            open(Anchor::Caret(line)),
            Rect::new(-3000.0, -464.0, 1520.0, 960.0)
        );
        // Points already are logical, so there the scale changes nothing.
        let area = Rect::new(-1920.0, -300.0, 1920.0, 1080.0);
        let retina = [screen("retina", area, area, 2.0)];
        let line = Anchor::Caret(Rect::<Logical>::new(-1500.0, -250.0, 1.0, 18.0));
        assert_eq!(
            open_at(&retina, line, WANTED, LEAST),
            Some(Rect::new(-1500.0, -232.0, 760.0, 480.0))
        );
    }

    #[test]
    fn opens_at_the_pointer_and_moves_back_from_the_edge() {
        assert_eq!(
            open(Anchor::Pointer(Point::new(500.0, 300.0))),
            Rect::new(500.0, 300.0, 760.0, 480.0)
        );
        assert_eq!(
            open(Anchor::Pointer(Point::new(1900.0, 1079.0))),
            Rect::new(1160.0, 552.0, 760.0, 480.0)
        );
        // On the taskbar, closer to the other monitor than to the work area.
        assert_eq!(
            open(Anchor::Pointer(Point::new(3.0, 1079.0))),
            Rect::new(3.0, 552.0, 760.0, 480.0)
        );
        assert_eq!(
            open(Anchor::Pointer(Point::new(-3839.0, 0.0))),
            Rect::new(-3744.0, 0.0, 1520.0, 960.0)
        );
        // The first column of the main monitor, not the last of the left one.
        assert_eq!(open(Anchor::Pointer(Point::new(0.0, 5.0))).x, 0.0);
        assert_eq!(open(Anchor::Pointer(Point::new(-1.0, 5.0))).x, -1520.0);
    }

    #[test]
    fn opens_in_the_middle_of_the_work_area() {
        assert_eq!(
            open(Anchor::Centre(Point::new(3.0, 3.0))),
            Rect::new(580.0, 276.0, 760.0, 480.0)
        );
    }

    #[test]
    fn the_last_place_is_kept_for_each_monitor() {
        let monitors = two_monitors();
        let on_main = Rect::new(100.0, 50.0, 760.0, 480.0);
        let on_left = Rect::new(-3000.0, -100.0, 1520.0, 960.0);
        let places = [on_main, on_left].map(|window| LastPlace::of(&monitors, window).unwrap());
        assert_eq!(places[0].monitor, "main");
        assert_eq!(places[1].monitor, "left");
        assert_eq!(places[1].corner, Point::new(372.0, 250.0));

        let near = |x| Anchor::Last(&places, Point::new(x, 10.0));
        assert_eq!(open(near(10.0)), on_main);
        assert_eq!(open(near(-10.0)), on_left);
    }

    #[test]
    fn a_monitor_without_room_is_passed_over() {
        let mut monitors = two_monitors();
        monitors[0].work.height = 0.0;
        let found = monitor_at(&monitors, Point::new(10.0, 10.0)).unwrap();
        assert_eq!(found.name, monitors[1].name);
    }

    #[test]
    fn a_monitor_that_has_gone_is_not_used() {
        let laptop = [two_monitors().remove(0)];
        let centre = Rect::new(580.0, 276.0, 760.0, 480.0);
        let places = [LastPlace {
            monitor: "left".into(),
            corner: Point::new(372.0, 250.0),
        }];
        let last = Anchor::Last(&places, Point::new(-3000.0, -100.0));
        assert_eq!(open_at(&laptop, last, WANTED, LEAST), Some(centre));

        let caret = Anchor::Caret(Rect::new(-3000.0, -500.0, 2.0, 36.0));
        assert_eq!(
            open_at(&laptop, caret, WANTED, LEAST),
            Some(Rect::new(0.0, 0.0, 760.0, 480.0))
        );
        assert_eq!(open_at::<Physical>(&[], caret, WANTED, LEAST), None);
        assert_eq!(LastPlace::of::<Physical>(&[], centre), None);
    }

    #[test]
    fn a_place_saved_on_a_larger_screen_is_brought_back() {
        let places = [LastPlace {
            monitor: "main".into(),
            corner: Point::new(3000.0, -40.0),
        }];
        assert_eq!(
            open(Anchor::Last(&places, Point::new(5.0, 5.0))),
            Rect::new(1160.0, 0.0, 760.0, 480.0)
        );
    }

    #[test]
    fn sizes_that_make_no_sense_still_give_a_window() {
        let monitors = two_monitors();
        let work = monitors[0].work;
        let centre = Anchor::Centre(Point::new(5.0, 5.0));
        let size = |wanted, least| {
            let window = open_at(&monitors, centre, wanted, least).unwrap();
            (window.width, window.height)
        };
        let huge = Size::new(9000.0, f64::INFINITY);
        assert_eq!(size(huge, LEAST), (work.width, work.height));
        assert_eq!(size(WANTED, huge), (work.width, work.height));
        assert_eq!(size(Size::new(-5.0, f64::NAN), LEAST), (420.0, 260.0));

        let places = [LastPlace {
            monitor: "main".into(),
            corner: Point::new(f64::NAN, f64::INFINITY),
        }];
        let window = open(Anchor::Last(&places, Point::new(5.0, 5.0)));
        assert!(window.x >= work.x && window.right() <= work.right());
        assert!(window.y >= work.y && window.bottom() <= work.bottom());
    }

    // Every caret position on monitors of several sizes and scales, on both
    // sides of the origin, with a taskbar on each side.
    #[test]
    fn never_leaves_the_monitor_or_covers_the_line() {
        for (x, y) in [(0.0, 0.0), (-2560.0, -1440.0), (1920.0, 333.0)] {
            for (width, height) in [(1024.0, 768.0), (1366.0, 768.0), (2560.0, 1440.0)] {
                for scale in [1.0, 1.25, 1.5, 2.0] {
                    for bar in [
                        [0.0; 4],
                        [48.0, 0.0, 0.0, 0.0],
                        [0.0, 48.0, 0.0, 0.0],
                        [0.0, 0.0, 48.0, 0.0],
                        [0.0, 0.0, 0.0, 48.0],
                    ] {
                        let [left, top, right, bottom] = bar;
                        let area = Rect::new(x, y, width, height);
                        let work = Rect::new(
                            x + left,
                            y + top,
                            width - left - right,
                            height - top - bottom,
                        );
                        check_every_line(&screen("one", area, work, scale));
                        let points = |rect: Rect<Physical>| {
                            Rect::<Logical>::new(rect.x, rect.y, rect.width, rect.height)
                        };
                        check_every_line(&screen("one", points(area), points(work), scale));
                    }
                }
            }
        }
    }

    fn check_every_line<U: Unit + std::fmt::Debug>(monitor: &Monitor<U>) {
        let (area, work) = (monitor.area, monitor.work);
        let unit = U::per_logical(monitor.scale);
        let least = |length: f64, room: f64| (length * unit).round().min(room);
        let tall = 18.0 * unit;
        for step_x in 0..12 {
            for step_y in 0..40 {
                let line = Rect::new(
                    area.x + (area.width - 1.0) * f64::from(step_x) / 11.0,
                    area.y + (area.height - tall) * f64::from(step_y) / 39.0,
                    1.0,
                    tall,
                );
                let monitors = std::slice::from_ref(monitor);
                let window = open_at(monitors, Anchor::Caret(line), WANTED, LEAST).unwrap();
                let context = || format!("{line:?} {window:?} {monitor:?}");
                assert!(
                    window.x >= work.x && window.right() <= work.right(),
                    "{}",
                    context()
                );
                assert!(
                    window.y >= work.y && window.bottom() <= work.bottom(),
                    "{}",
                    context()
                );
                assert!(
                    window.width >= least(LEAST.width, work.width),
                    "{}",
                    context()
                );
                assert!(
                    window.height >= least(LEAST.height, work.height),
                    "{}",
                    context()
                );

                let room = |before: f64, after: f64| before.max(after) - 1.0;
                let under_or_above = room(line.y - work.y, work.bottom() - line.bottom());
                let left_or_right = room(line.x - work.x, work.right() - line.right());
                let clear = if under_or_above >= least(LEAST.height, work.height) {
                    window.bottom() <= line.y || window.y >= line.bottom()
                } else if left_or_right >= least(LEAST.width, work.width) {
                    window.right() <= line.x || window.x >= line.right()
                } else {
                    true
                };
                assert!(clear, "{}", context());
            }
        }
    }

    #[test]
    fn a_caret_on_any_monitor_is_believed() {
        let monitors = two_monitors();
        for caret in [
            Rect::new(300.0, 400.0, 1.0, 17.0),
            Rect::new(300.0, 400.0, 0.0, 17.0),
            Rect::new(-3000.0, -500.0, 2.0, 40.0),
        ] {
            assert_eq!(believable(&monitors, caret), Some(caret));
        }
    }

    #[test]
    fn an_empty_or_faraway_caret_is_not_believed() {
        let monitors = two_monitors();
        for caret in [
            Rect::new(0.0, 0.0, 0.0, 0.0),
            Rect::new(300.0, 400.0, 1.0, -17.0),
            Rect::new(-32000.0, -32000.0, 1.0, 17.0),
            Rect::new(1920.0, 100.0, 1.0, 17.0),
            Rect::new(10.0, 10.0, 1.0, 90000.0),
            Rect::new(10.0, 10.0, f64::INFINITY, 17.0),
            Rect::new(f64::NAN, 10.0, 1.0, 17.0),
            Rect::new(10.0, 10.0, 1.0, f64::NAN),
        ] {
            assert_eq!(believable(&monitors, caret), None, "{caret:?}");
        }
        assert_eq!(
            believable(&[], Rect::<Logical>::new(1.0, 1.0, 1.0, 9.0)),
            None
        );
    }

    #[test]
    fn mac_coordinates_are_turned_over() {
        // The main screen without its 25 point menu bar and 70 point Dock.
        assert_eq!(
            from_bottom_left(0.0, 70.0, 1440.0, 805.0, 900.0),
            Rect::new(0.0, 25.0, 1440.0, 805.0)
        );
        // A screen above the main one, and one below it.
        assert_eq!(
            from_bottom_left(-200.0, 900.0, 1920.0, 1080.0, 900.0),
            Rect::new(-200.0, -1080.0, 1920.0, 1080.0)
        );
        assert_eq!(
            from_bottom_left(0.0, -1080.0, 1920.0, 1080.0, 900.0),
            Rect::new(0.0, 900.0, 1920.0, 1080.0)
        );
    }

    #[test]
    fn an_answer_in_time_is_passed_on() {
        static APP: Asking = Asking::new();
        let deadline = || Instant::now() + Duration::from_secs(5);
        assert_eq!(APP.ask(deadline(), || Some(7)), Some(7));
        assert_eq!(APP.ask(deadline(), || None::<u32>), None);
        assert_eq!(APP.ask(deadline(), || Some(8)), Some(8));
    }

    #[test]
    fn a_silent_app_is_given_up_on_and_not_asked_twice() {
        static APP: Asking = Asking::new();
        let (answer, wait) = mpsc::channel::<u32>();
        let started = Instant::now();
        assert_eq!(APP.ask(started + PATIENCE, move || wait.recv().ok()), None);
        assert!(started.elapsed() >= PATIENCE);
        assert!(started.elapsed() < Duration::from_secs(1));

        for _ in 0..50 {
            let far = Instant::now() + Duration::from_secs(60);
            let second = APP.ask(far, || -> Option<u32> { panic!("asked twice") });
            assert_eq!(second, None);
        }

        answer.send(1).unwrap();
        let limit = Instant::now() + Duration::from_secs(5);
        while APP.ask(limit, || Some(2)) != Some(2) {
            assert!(Instant::now() < limit, "never free again");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_question_that_panics_does_not_block_the_next() {
        static APP: Asking = Asking::new();
        let deadline = || Instant::now() + Duration::from_secs(5);
        assert_eq!(
            APP.ask(deadline(), || -> Option<u32> { panic!("on purpose") }),
            None
        );
        assert_eq!(APP.ask(deadline(), || Some(3)), Some(3));
    }
}
