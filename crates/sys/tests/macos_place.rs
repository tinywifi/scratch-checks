// AppKit only lists the screens on the main thread, and the usual test harness
// runs every test on another one. So this file is a plain program.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use hoardling_sys::macos::place::{caret, monitors, pointer};
    use hoardling_sys::place::Rect;
    use std::time::{Duration, Instant};

    let monitors = monitors();
    println!("{monitors:#?}");
    let areas: Vec<_> = monitors.iter().map(|monitor| monitor.area).collect();
    let expected: Vec<_> = displays::bounds()
        .into_iter()
        .map(|[x, y, width, height]| Rect::new(x, y, width, height))
        .collect();
    assert_eq!(areas.len(), expected.len());
    assert!(expected.iter().all(|bounds| areas.contains(bounds)));
    for monitor in &monitors {
        let (area, work) = (monitor.area, monitor.work);
        assert_eq!(monitor.name.len(), 36, "a display UUID");
        assert!(monitor.scale >= 1.0);
        assert!(work.x >= area.x && work.right() <= area.right());
        assert!(work.y >= area.y && work.bottom() <= area.bottom());
    }
    let main = &monitors[0];
    assert_eq!((main.area.x, main.area.y), (0.0, 0.0));
    // The menu bar takes its space from the top, so y was turned over.
    assert!(main.work == main.area || main.work.y > 0.0);

    let pointer = pointer().expect("a pointer");
    println!("{pointer:?}");
    assert!(areas.iter().any(|area| {
        (area.x..=area.right()).contains(&pointer.x)
            && (area.y..=area.bottom()).contains(&pointer.y)
    }));

    let mut waits: Vec<Duration> = (0..5)
        .map(|_| {
            let started = Instant::now();
            println!("{:?}", caret(&monitors));
            started.elapsed()
        })
        .collect();
    println!("permission {}, {waits:?}", displays::trusted());
    waits.sort();
    assert!(waits[2] < Duration::from_millis(30));
}

#[cfg(target_os = "macos")]
mod displays {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Bounds([f64; 4]);

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(display: u32) -> Bounds;
        fn AXIsProcessTrusted() -> u8;
    }

    /// Position and size, with y already counted from the top.
    pub fn bounds() -> Vec<[f64; 4]> {
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        // SAFETY: the list holds as many displays as it says.
        let error = unsafe { CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) };
        assert_eq!(error, 0);
        displays[..count as usize]
            .iter()
            // SAFETY: plain query. The struct is four doubles, like CGRect.
            .map(|display| unsafe { CGDisplayBounds(*display) }.0)
            .collect()
    }

    pub fn trusted() -> bool {
        // SAFETY: plain query.
        unsafe { AXIsProcessTrusted() != 0 }
    }
}
