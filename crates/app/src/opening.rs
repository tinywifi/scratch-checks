//! Where the window opens, and what is kept of its size and place.

use crate::{LookName, settings::OpenAt};
use hoardling_sys::place::{Anchor, LastPlace, Logical, Monitor, Point, Rect, Size, Unit, open_at};

/// Size and place of the window on each monitor it has been on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Places(Vec<Kept>);

// In logical pixels, so both still fit after the scaling was changed.
#[derive(Debug, Clone, PartialEq)]
struct Kept {
    look: LookName,
    last: LastPlace,
    size: Size<Logical>,
}

/// The window since it was opened.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened<U> {
    look: LookName,
    /// Where to put it, with its frame if it has one.
    pub rect: Rect<U>,
    size: Size<Logical>,
    // Larger than `size` where the screen had no room for it.
    wanted: Size<Logical>,
    moved: bool,
    monitors: Vec<Monitor<U>>,
    // The name of the monitor it was last seen on.
    on: String,
}

impl<U: Unit> Opened<U> {
    /// Moves and resizes the window to `rect`. Call it before the window is shown, and once more
    /// afterwards if it is elsewhere.
    pub fn put(&self, position: impl Fn(Point<U>), size: impl Fn(Size<U>)) {
        // On macOS a new size moves the upper edge, and on Windows both can change when the window
        // gets to a monitor with another scaling. The second round puts that right.
        for _ in 0..2 {
            position(Point::new(self.rect.x, self.rect.y));
            size(Size::new(self.rect.width, self.rect.height));
        }
    }
}

impl Places {
    /// Takes what `text` gave. A line that makes no sense is left out.
    pub fn parse(text: &str) -> Places {
        Places(text.lines().filter_map(Kept::parse).collect())
    }

    /// What to write to the disk, a line for each monitor and look.
    pub fn text(&self) -> String {
        let line = |Kept { look, last, size }: &Kept| {
            let prefix = match look {
                LookName::Sheet => "",
                LookName::Menu => "menu ",
                LookName::Workbench => "workbench ",
                LookName::Glide => "glide ",
                LookName::Still => "still ",
                LookName::Inset => "inset ",
            };
            let (corner, name) = (last.corner, &last.monitor);
            format!(
                "{prefix}{} {} {} {} {name}\n",
                corner.x, corner.y, size.width, size.height
            )
        };
        self.0.iter().map(line).collect()
    }

    /// `scale` is that of the text. `caret` is only called if the setting asks for it, because another app has to answer.
    /// `None` only without a monitor that has room for a window.
    pub fn open<U: Unit>(
        &self,
        look: LookName,
        scale: f64,
        at: OpenAt,
        monitors: &[Monitor<U>],
        caret: impl FnOnce() -> Option<Rect<U>>,
        pointer: Option<Point<U>>,
    ) -> Option<Opened<U>> {
        let caret = if at == OpenAt::Caret { caret() } else { None };
        // The main monitor starts there.
        let point = pointer.unwrap_or(Point::new(0.0, 0.0));
        let near = caret.unwrap_or(Rect::new(point.x, point.y, 0.0, 0.0));
        let (on, _) = measure(monitors, near)?;
        let kept = self
            .0
            .iter()
            .find(|kept| kept.look == look && kept.last.monitor == on.monitor);
        let last = kept.map_or(&[][..], |kept| std::slice::from_ref(&kept.last));
        let anchor = match (at, caret) {
            (_, Some(line)) => Anchor::Caret(line),
            (OpenAt::Caret | OpenAt::Pointer, None) if pointer.is_some() => Anchor::Pointer(point),
            (OpenAt::Last, None) => Anchor::Last(last, point),
            _ => Anchor::Centre(point),
        };
        let wanted = kept.map_or(normal(look, scale), |kept| kept.size);
        fit((look, scale), monitors, anchor, wanted)
    }

    /// Takes over where the window is now. True if there is something new to write. The place it
    /// was opened at is not new, so it does not matter which moves were our own. A place it got
    /// because the monitors changed is not new either.
    pub fn keep<U: Unit + PartialEq>(
        &mut self,
        monitors: &[Monitor<U>],
        opened: &mut Opened<U>,
        now: Rect<U>,
    ) -> bool {
        // Windows puts a minimized window far outside.
        let visible = |monitor: &Monitor<U>| {
            let area = &monitor.area;
            now.x < area.right()
                && now.right() > area.x
                && now.y < area.bottom()
                && now.bottom() > area.y
        };
        if !monitors.iter().any(visible) {
            return false;
        }
        let Some((last, size)) = measure(monitors, now) else {
            return false;
        };
        let unless_changed = |now, opened, wanted| if same(now, opened) { wanted } else { now };
        let (was, wanted) = (opened.size, opened.wanted);
        let wanted = Size::new(
            unless_changed(size.width, was.width, wanted.width),
            unless_changed(size.height, was.height, wanted.height),
        );
        // The system has a reason to move the window only if the monitor it was on or the one it
        // is on now came, went or changed. Nobody tells about that before the window moves.
        let unchanged = |name: &str| {
            let find = |all: &[Monitor<U>]| {
                let found = all.iter().find(|m| m.name == name);
                found.map(|m| (m.area, m.scale))
            };
            find(monitors).is_some() && find(monitors) == find(&opened.monitors)
        };
        let by_the_person = unchanged(&opened.on) && unchanged(&last.monitor);
        opened.monitors = monitors.to_vec();
        opened.on = last.monitor.clone();
        if !by_the_person {
            (opened.rect, opened.size, opened.wanted) = (now, size, wanted);
            opened.moved = false;
            return false;
        }
        opened.moved |= !(same(now.x, opened.rect.x)
            && same(now.y, opened.rect.y)
            && same(now.width, opened.rect.width)
            && same(now.height, opened.rect.height));
        if !opened.moved {
            return false;
        }
        let kept = Kept {
            look: opened.look,
            last,
            size: wanted,
        };
        let place =
            |old: &&mut Kept| old.look == opened.look && old.last.monitor == kept.last.monitor;
        match self.0.iter_mut().find(place) {
            Some(old) if *old == kept => return false,
            Some(old) => *old = kept,
            None => self.0.push(kept),
        }
        true
    }

    /// Forgets the monitor the window is on, and gives the middle of it at the normal size.
    pub fn reset<U: Unit>(
        &mut self,
        look: LookName,
        scale: f64,
        monitors: &[Monitor<U>],
        now: Rect<U>,
    ) -> Option<Opened<U>> {
        let (on, _) = measure(monitors, now)?;
        self.0
            .retain(|kept| kept.look != look || kept.last.monitor != on.monitor);
        let middle = Point::new(now.x + now.width / 2.0, now.y + now.height / 2.0);
        let wanted = normal(look, scale);
        fit((look, scale), monitors, Anchor::Centre(middle), wanted)
    }
}

impl Kept {
    fn parse(line: &str) -> Option<Kept> {
        let (look, line) = match line.split_once(' ')? {
            ("menu", rest) => (LookName::Menu, rest),
            ("workbench", rest) => (LookName::Workbench, rest),
            ("glide", rest) => (LookName::Glide, rest),
            ("still", rest) => (LookName::Still, rest),
            ("inset", rest) => (LookName::Inset, rest),
            _ => (LookName::Sheet, line),
        };
        let mut parts = line.splitn(5, ' ');
        let mut number = || parts.next()?.parse().ok().filter(|n: &f64| n.is_finite());
        let corner = Point::new(number()?, number()?);
        let size = Size::new(number()?, number()?);
        let monitor = parts.next().filter(|name| !name.is_empty())?.to_string();
        Some(Kept {
            look,
            last: LastPlace { monitor, corner },
            size,
        })
    }
}

/// The size of a look that the person has not resized. This and `least` are also in main.slint.
/// `scale` is that of the text.
pub fn normal(look: LookName, scale: f64) -> Size<Logical> {
    let (width, height) = match look {
        LookName::Sheet => (832.0, 520.0),
        LookName::Menu => (380.0, 460.0),
        LookName::Workbench => (860.0, 528.0),
        LookName::Glide => (680.0, 580.0),
        LookName::Still => (492.0, 426.0),
        LookName::Inset => (380.0, 368.0),
    };
    Size::new(width * scale, height * scale)
}

fn least(look: LookName, scale: f64) -> Size<Logical> {
    let (width, height) = match look {
        LookName::Sheet | LookName::Glide => (480.0, 260.0),
        LookName::Menu => (380.0, 260.0),
        LookName::Workbench => (640.0, 260.0),
        LookName::Still => (480.0, 346.0),
        LookName::Inset => (380.0, 275.0),
    };
    Size::new(width * scale, height * scale)
}

/// The size after a change of the look. One that the person chose stays where the new look allows it.
pub(crate) fn after_change(
    old: LookName,
    new: LookName,
    scale: f64,
    now: Size<Logical>,
) -> Size<Logical> {
    let least = least(new, scale);
    let chosen = !alike(now, normal(old, scale));
    if chosen && now.width >= least.width && now.height >= least.height {
        now
    } else {
        normal(new, scale)
    }
}

pub(crate) fn alike(a: Size<Logical>, b: Size<Logical>) -> bool {
    same(a.width, b.width) && same(a.height, b.height)
}

fn fit<U: Unit>(
    (look, scale): (LookName, f64),
    monitors: &[Monitor<U>],
    anchor: Anchor<'_, U>,
    wanted: Size<Logical>,
) -> Option<Opened<U>> {
    let rect = open_at(monitors, anchor, wanted, least(look, scale))?;
    let (on, size) = measure(monitors, rect)?;
    Some(Opened {
        look,
        rect,
        size,
        wanted,
        moved: false,
        monitors: monitors.to_vec(),
        on: on.monitor,
    })
}

/// The monitor the middle of `rect` is on, the place there, and the size without the scaling.
fn measure<U: Unit>(monitors: &[Monitor<U>], rect: Rect<U>) -> Option<(LastPlace, Size<Logical>)> {
    let place = LastPlace::of(monitors, rect)?;
    let monitor = monitors.iter().find(|m| m.name == place.monitor)?;
    let unit = U::per_logical(monitor.scale);
    let size = Size::new(rect.width / unit, rect.height / unit);
    Some((place, size))
}

// The system rounds to whole pixels.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_sys::place::Physical;
    use std::cell::Cell;

    // The main monitor with a taskbar at the bottom, and one with twice the scaling to the left.
    fn two_monitors() -> Vec<Monitor<Physical>> {
        vec![
            Monitor {
                name: "main".into(),
                area: Rect::new(0.0, 0.0, 1920.0, 1080.0),
                work: Rect::new(0.0, 0.0, 1920.0, 1040.0),
                scale: 1.0,
            },
            Monitor {
                name: r"\\?\DISPLAY#left one".into(),
                area: Rect::new(-3840.0, 0.0, 3840.0, 2160.0),
                work: Rect::new(-3840.0, 0.0, 3840.0, 2160.0),
                scale: 2.0,
            },
        ]
    }

    const ON_MAIN: (f64, f64) = (500.0, 300.0);
    const ON_LEFT: (f64, f64) = (-2000.0, 300.0);

    fn point((x, y): (f64, f64)) -> Option<Point<Physical>> {
        Some(Point::new(x, y))
    }

    fn open(places: &Places, at: OpenAt, pointer: (f64, f64)) -> Opened<Physical> {
        let caret = || Some(Rect::new(100.0, 200.0, 1.0, 20.0));
        places
            .open(
                LookName::Sheet,
                1.0,
                at,
                &two_monitors(),
                caret,
                point(pointer),
            )
            .unwrap()
    }

    /// Opens the window, lets a person put it at `now`, and says whether that is to be written.
    fn put(places: &mut Places, pointer: (f64, f64), now: Rect<Physical>) -> bool {
        let mut opened = open(places, OpenAt::Last, pointer);
        places.keep(&two_monitors(), &mut opened, now)
    }

    #[test]
    fn opens_where_the_setting_says() {
        let mut places = Places::default();
        let normal = |x, y| Rect::new(x, y, 832.0, 520.0);
        assert_eq!(
            open(&places, OpenAt::Caret, ON_MAIN).rect,
            normal(100.0, 220.0)
        );
        assert_eq!(
            open(&places, OpenAt::Pointer, ON_MAIN).rect,
            normal(500.0, 300.0)
        );
        assert_eq!(
            open(&places, OpenAt::Centre, ON_MAIN).rect,
            normal(544.0, 260.0)
        );
        assert_eq!(
            open(&places, OpenAt::Last, ON_MAIN).rect,
            normal(544.0, 260.0)
        );

        put(&mut places, ON_MAIN, normal(50.0, 60.0));
        assert_eq!(
            open(&places, OpenAt::Last, ON_MAIN).rect,
            normal(50.0, 60.0)
        );
        assert_eq!(
            open(&places, OpenAt::Centre, ON_MAIN).rect,
            normal(544.0, 260.0)
        );
    }

    #[test]
    fn no_caret_falls_back_to_the_pointer() {
        let opened = Places::default()
            .open(
                LookName::Sheet,
                1.0,
                OpenAt::Caret,
                &two_monitors(),
                || None,
                point(ON_MAIN),
            )
            .unwrap();
        assert_eq!(opened.rect, Rect::new(500.0, 300.0, 832.0, 520.0));
    }

    #[test]
    fn without_a_pointer_it_opens_in_the_middle_of_the_main_monitor() {
        for at in [OpenAt::Caret, OpenAt::Pointer, OpenAt::Centre, OpenAt::Last] {
            let opened =
                Places::default().open(LookName::Sheet, 1.0, at, &two_monitors(), || None, None);
            assert_eq!(
                opened.unwrap().rect,
                Rect::new(544.0, 260.0, 832.0, 520.0),
                "{at:?}"
            );
        }
    }

    #[test]
    fn other_settings_do_not_ask_for_the_caret() {
        for at in [OpenAt::Pointer, OpenAt::Centre, OpenAt::Last] {
            let caret = || panic!("asked for {at:?}");
            Places::default().open(
                LookName::Sheet,
                1.0,
                at,
                &two_monitors(),
                caret,
                point(ON_MAIN),
            );
        }
    }

    #[test]
    fn without_a_monitor_there_is_no_place() {
        let mut places = Places::default();
        let mut opened = open(&places, OpenAt::Centre, ON_MAIN);
        let rect = Rect::new(1.0, 2.0, 800.0, 500.0);
        assert_eq!(
            places.open::<Physical>(LookName::Sheet, 1.0, OpenAt::Last, &[], || None, None),
            None
        );
        assert!(!places.keep(&[], &mut opened, rect));
        assert_eq!(places.reset(LookName::Sheet, 1.0, &[], rect), None);
    }

    #[test]
    fn place_is_kept_per_monitor() {
        let mut places = Places::default();
        let main = Rect::new(50.0, 60.0, 900.0, 600.0);
        let left = Rect::new(-3000.0, 400.0, 1600.0, 1000.0);
        assert!(put(&mut places, ON_MAIN, main));
        assert!(put(&mut places, ON_LEFT, left));
        assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, main);
        assert_eq!(open(&places, OpenAt::Last, ON_LEFT).rect, left);

        // The size counts wherever the window opens on that monitor.
        let at_caret = open(&places, OpenAt::Caret, ON_LEFT).rect;
        assert_eq!((at_caret.width, at_caret.height), (900.0, 600.0));
        let at_pointer = open(&places, OpenAt::Pointer, ON_LEFT).rect;
        assert_eq!((at_pointer.width, at_pointer.height), (1600.0, 1000.0));
    }

    #[test]
    fn size_and_place_follow_the_scaling() {
        let mut places = Places::default();
        put(&mut places, ON_MAIN, Rect::new(100.0, 50.0, 800.0, 500.0));
        let mut monitors = two_monitors();
        monitors[0].scale = 1.5;
        let opened = places.open(
            LookName::Sheet,
            1.0,
            OpenAt::Last,
            &monitors,
            || None,
            point(ON_MAIN),
        );
        assert_eq!(opened.unwrap().rect, Rect::new(150.0, 75.0, 1200.0, 750.0));

        // Points on macOS stay as they are.
        let retina = [Monitor::<Logical> {
            name: "main".into(),
            area: Rect::new(0.0, 0.0, 1440.0, 900.0),
            work: Rect::new(0.0, 25.0, 1440.0, 805.0),
            scale: 2.0,
        }];
        let opened = places.open(LookName::Sheet, 1.0, OpenAt::Last, &retina, || None, None);
        assert_eq!(opened.unwrap().rect, Rect::new(100.0, 75.0, 800.0, 500.0));
    }

    #[test]
    fn a_place_that_no_longer_fits_is_brought_back() {
        let mut places = Places::default();
        put(&mut places, ON_MAIN, Rect::new(1000.0, 500.0, 900.0, 520.0));
        let mut small = vec![two_monitors().remove(0)];
        small[0].area = Rect::new(0.0, 0.0, 1280.0, 720.0);
        small[0].work = Rect::new(0.0, 0.0, 1280.0, 680.0);
        let opened = places.open(
            LookName::Sheet,
            1.0,
            OpenAt::Last,
            &small,
            || None,
            point(ON_MAIN),
        );
        assert_eq!(opened.unwrap().rect, Rect::new(380.0, 160.0, 900.0, 520.0));
    }

    #[test]
    fn a_monitor_that_is_gone_keeps_its_place_for_later() {
        let mut places = Places::default();
        let left = Rect::new(-3000.0, 400.0, 1600.0, 1000.0);
        put(&mut places, ON_LEFT, left);
        let main = [two_monitors().remove(0)];
        let opened = places.open(
            LookName::Sheet,
            1.0,
            OpenAt::Last,
            &main,
            || None,
            point(ON_LEFT),
        );
        assert_eq!(opened.unwrap().rect, Rect::new(544.0, 260.0, 832.0, 520.0));
        assert_eq!(open(&places, OpenAt::Last, ON_LEFT).rect, left);
    }

    #[test]
    fn a_monitor_that_goes_away_does_not_count_as_a_move() {
        let mut places = Places::default();
        let main = Rect::new(50.0, 60.0, 900.0, 600.0);
        put(&mut places, ON_MAIN, main);
        let caret = || Some(Rect::new(-3000.0, 1500.0, 2.0, 40.0));
        let mut opened = places
            .open(
                LookName::Sheet,
                1.0,
                OpenAt::Caret,
                &two_monitors(),
                caret,
                point(ON_LEFT),
            )
            .unwrap();
        // Resized, so the size the window opened with no longer counts.
        let left = Rect::new(-3000.0, 100.0, 1800.0, 1200.0);
        assert!(places.keep(&two_monitors(), &mut opened, left));

        let only_main = [two_monitors().remove(0)];
        let by_windows = Rect::new(200.0, 100.0, 900.0, 600.0);
        assert!(!places.keep(&only_main, &mut opened, by_windows));
        assert!(!places.keep(&only_main, &mut opened, by_windows));
        assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, main);
        assert_eq!(open(&places, OpenAt::Last, ON_LEFT).rect, left);

        let moved = Rect::new(300.0, 100.0, 900.0, 600.0);
        assert!(places.keep(&only_main, &mut opened, moved));
        assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, moved);
    }

    #[test]
    fn a_change_of_other_monitors_or_of_the_taskbar_does_not_lose_the_next_move() {
        let main = [two_monitors().remove(0)];
        let mut taskbar_hidden = two_monitors();
        taskbar_hidden[0].work = taskbar_hidden[0].area;
        for (before, after) in [
            (&main[..], &two_monitors()[..]),
            (&two_monitors(), &main),
            (&two_monitors(), &taskbar_hidden),
        ] {
            let mut places = Places::default();
            let opened = places.open(
                LookName::Sheet,
                1.0,
                OpenAt::Centre,
                before,
                || None,
                point(ON_MAIN),
            );
            let moved = Rect::new(50.0, 60.0, 832.0, 520.0);
            assert!(places.keep(after, &mut opened.unwrap(), moved));
            assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, moved);
        }
    }

    #[test]
    fn a_new_scaling_of_its_monitor_does_not_count_as_a_move() {
        let mut places = Places::default();
        let caret = || Some(Rect::new(100.0, 500.0, 1.0, 20.0));
        put(&mut places, ON_MAIN, Rect::new(0.0, 0.0, 800.0, 700.0));
        let kept = places.clone();
        // There was no room for the whole height.
        let mut opened = places
            .open(
                LookName::Sheet,
                1.0,
                OpenAt::Caret,
                &two_monitors(),
                caret,
                point(ON_MAIN),
            )
            .unwrap();
        assert_eq!(opened.rect.height, 520.0);

        let mut scaled = two_monitors();
        scaled[0].scale = 1.25;
        let by_windows = Rect::new(100.0, 390.0, 1000.0, 650.0);
        assert!(!places.keep(&scaled, &mut opened, by_windows));
        assert_eq!(places, kept);

        // A move by a person then stores the place and still the size they once chose.
        let moved = Rect::new(125.0, 250.0, 1000.0, 650.0);
        assert!(places.keep(&scaled, &mut opened, moved));
        assert_eq!(places.0[0].size, Size::new(800.0, 700.0));
        assert_eq!(places.0[0].last.corner, Point::new(100.0, 200.0));
    }

    // As macOS and winit do it: the place is worked out from the height at that moment, and a new
    // size leaves the lower edge where it is.
    #[test]
    fn the_window_ends_up_where_it_should_with_another_height() {
        let mut places = Places::default();
        let main = Rect::new(50.0, 60.0, 900.0, 600.0);
        put(&mut places, ON_MAIN, main);
        let now = Cell::new(Rect::<Physical>::new(0.0, 0.0, 832.0, 520.0));
        open(&places, OpenAt::Last, ON_MAIN).put(
            |at| now.set(Rect::new(at.x, at.y, now.get().width, now.get().height)),
            |size| {
                let top = now.get().bottom() - size.height;
                now.set(Rect::new(now.get().x, top, size.width, size.height));
            },
        );
        assert_eq!(now.get(), main);
    }

    #[test]
    fn it_never_gets_smaller_than_can_be_used() {
        let mut places = Places::default();
        put(&mut places, ON_MAIN, Rect::new(100.0, 50.0, 30.0, 0.0));
        let rect = open(&places, OpenAt::Last, ON_MAIN).rect;
        assert_eq!((rect.width, rect.height), (480.0, 260.0));
    }

    #[test]
    fn opening_is_not_a_move() {
        let mut places = Places::default();
        for at in [OpenAt::Caret, OpenAt::Pointer, OpenAt::Centre, OpenAt::Last] {
            let mut opened = open(&places, at, ON_MAIN);
            let rect = opened.rect;
            assert!(!places.keep(&two_monitors(), &mut opened, rect));
        }
        assert_eq!(places, Places::default());
    }

    #[test]
    fn moving_back_is_a_move_too() {
        let mut places = Places::default();
        let monitors = two_monitors();
        let mut opened = open(&places, OpenAt::Pointer, ON_MAIN);
        let start = opened.rect;
        assert!(places.keep(&monitors, &mut opened, Rect::new(10.0, 10.0, 900.0, 440.0)));
        assert!(places.keep(&monitors, &mut opened, start));
        assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, start);
        assert!(!places.keep(&monitors, &mut opened, start), "not new");
    }

    // Under a caret near the edge the window is lower than the person wants it.
    #[test]
    fn a_window_that_had_to_shrink_keeps_its_size() {
        let mut places = Places::default();
        put(&mut places, ON_MAIN, Rect::new(0.0, 0.0, 800.0, 700.0));
        let caret = || Some(Rect::new(100.0, 500.0, 1.0, 20.0));
        let mut opened = places
            .open(
                LookName::Sheet,
                1.0,
                OpenAt::Caret,
                &two_monitors(),
                caret,
                point(ON_MAIN),
            )
            .unwrap();
        assert_eq!(opened.rect, Rect::new(100.0, 520.0, 800.0, 520.0));

        let wider = Rect::new(100.0, 520.0, 1000.0, 520.0);
        assert!(places.keep(&two_monitors(), &mut opened, wider));
        let rect = open(&places, OpenAt::Last, ON_MAIN).rect;
        assert_eq!((rect.width, rect.height), (1000.0, 700.0));
    }

    #[test]
    fn a_new_scaling_on_the_way_is_not_a_new_size() {
        let mut places = Places::default();
        let mut opened = open(&places, OpenAt::Pointer, ON_MAIN);
        let on_left = Rect::new(-3000.0, 400.0, 1664.0, 1040.0);
        assert!(places.keep(&two_monitors(), &mut opened, on_left));
        assert_eq!(open(&places, OpenAt::Last, ON_LEFT).rect, on_left);
        assert_eq!(places.0[0].size, Size::new(832.0, 520.0));
        assert_eq!(places.0.len(), 1);
    }

    #[test]
    fn a_minimized_window_keeps_its_place() {
        let mut places = Places::default();
        let hidden_by_windows = Rect::new(-32000.0, -32000.0, 160.0, 28.0);
        let mut opened = open(&places, OpenAt::Centre, ON_MAIN);
        let before = opened.rect;
        for now in [hidden_by_windows, before] {
            assert!(!places.keep(&two_monitors(), &mut opened, now));
        }
        assert_eq!(places, Places::default());
    }

    #[test]
    fn reset_forgets_this_monitor_only() {
        let mut places = Places::default();
        let main = Rect::new(50.0, 60.0, 900.0, 600.0);
        let left = Rect::new(-3000.0, 400.0, 1600.0, 1000.0);
        put(&mut places, ON_MAIN, main);
        put(&mut places, ON_LEFT, left);

        let mut opened = places
            .reset(LookName::Sheet, 1.0, &two_monitors(), left)
            .unwrap();
        let middle = Rect::new(-2752.0, 560.0, 1664.0, 1040.0);
        assert_eq!(opened.rect, middle);
        assert!(!places.keep(&two_monitors(), &mut opened, middle));
        assert_eq!(open(&places, OpenAt::Last, ON_LEFT).rect, middle);
        assert_eq!(open(&places, OpenAt::Last, ON_MAIN).rect, main);
    }

    #[test]
    fn what_was_written_is_read_again() {
        let mut places = Places::default();
        assert_eq!(Places::parse(&places.text()), places);
        put(&mut places, ON_MAIN, Rect::new(51.0, 60.0, 900.0, 600.0));
        put(
            &mut places,
            ON_LEFT,
            Rect::new(-3001.0, 400.0, 1601.0, 1000.0),
        );
        assert_eq!(places.0.len(), 2);
        assert_eq!(Places::parse(&places.text()), places);
    }

    #[test]
    fn a_line_that_makes_no_sense_is_left_out() {
        let text = "\n10 20 800 500 main\r\n10 20 800 left\nNaN 0 800 500 left\n\
                    0 0 inf 500 left\n10 20 800 500 \nhello\n1 2 800 500 left one\n";
        let places = Places::parse(text);
        let names: Vec<&str> = places.0.iter().map(|k| k.last.monitor.as_str()).collect();
        assert_eq!(names, ["main", "left one"]);
        assert_eq!(places.0[0].size, Size::new(800.0, 500.0));
        assert_eq!(places.0[0].last.corner, Point::new(10.0, 20.0));
    }

    #[test]
    fn each_look_keeps_its_own_place_on_the_same_monitor() {
        let monitors = two_monitors();
        let mut places = Places::default();
        let show = |places: &Places, look| {
            places
                .open(look, 1.0, OpenAt::Last, &monitors, || None, point(ON_MAIN))
                .unwrap()
        };
        for (look, width, height) in [
            (LookName::Menu, 380., 460.),
            (LookName::Workbench, 860., 528.),
        ] {
            let mut opened = show(&places, look);
            assert_eq!((opened.rect.width, opened.rect.height), (width, height));
            let rect = Rect::new(width, 10., width, height);
            assert!(places.keep(&monitors, &mut opened, rect));
        }
        let mut places = Places::parse(&places.text());
        let menu = show(&places, LookName::Menu).rect;
        assert_eq!(menu.x, 380.);
        places.reset(LookName::Menu, 1.0, &monitors, menu).unwrap();
        assert_ne!(show(&places, LookName::Menu).rect.x, 380.);
        assert_eq!(show(&places, LookName::Workbench).rect.x, 860.);
        assert_eq!(show(&places, LookName::Sheet).rect.width, 832.);
    }

    #[test]
    fn another_look_keeps_a_size_that_the_person_chose_if_it_can() {
        use LookName::{Inset, Menu, Sheet, Still, Workbench};
        let size = |width, height| Size::<Logical>::new(width, height);
        for (old, new, scale, now, then) in [
            (Sheet, Menu, 1.0, size(832.0, 520.0), size(380.0, 460.0)),
            (Sheet, Menu, 1.0, size(700.0, 600.0), size(700.0, 600.0)),
            // Too narrow, and too low.
            (Menu, Workbench, 1.0, size(500.0, 460.0), size(860.0, 528.0)),
            (Sheet, Still, 1.0, size(700.0, 300.0), size(492.0, 426.0)),
            (Sheet, Inset, 2.0, size(1664.0, 1040.0), size(760.0, 736.0)),
            (Sheet, Inset, 2.0, size(832.0, 520.0), size(760.0, 736.0)),
            (Sheet, Inset, 2.0, size(832.0, 550.0), size(832.0, 550.0)),
        ] {
            let after = after_change(old, new, scale, now);
            assert_eq!(after, then, "{old:?} to {new:?} from {now:?}");
        }
    }

    #[test]
    fn every_look_opens_with_its_own_size_and_grows_with_the_text() {
        let area = Rect::<Physical>::new(0.0, 0.0, 3840.0, 2160.0);
        let monitors = [Monitor {
            name: "main".into(),
            area,
            work: area,
            scale: 1.0,
        }];
        for (look, width, height) in [
            (LookName::Sheet, 832.0, 520.0),
            (LookName::Menu, 380.0, 460.0),
            (LookName::Workbench, 860.0, 528.0),
            (LookName::Glide, 680.0, 580.0),
            (LookName::Still, 492.0, 426.0),
            (LookName::Inset, 380.0, 368.0),
        ] {
            for scale in [1.0, 1.25, 2.0] {
                let places = Places::default();
                let opened = places.open(look, scale, OpenAt::Centre, &monitors, || None, None);
                let rect = opened.unwrap().rect;
                // The system has whole pixels.
                let whole = |side: f64| (side * scale).round();
                assert_eq!((rect.width, rect.height), (whole(width), whole(height)));
            }
        }
    }
}
