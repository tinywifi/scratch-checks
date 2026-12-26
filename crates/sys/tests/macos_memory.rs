//! What stays with this program after a window is gone, and what
//! `malloc_zone_pressure_relief` gives back of it.
//!
//! cargo test --release -p hoardling-sys --test macos_memory -- --ignored --nocapture
#![cfg(target_os = "macos")]

use std::time::{Duration, Instant};

unsafe extern "C" {
    // Null stands for every zone, and a goal of 0 for as much as there is.
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
}

/// In bytes, as the Activity Monitor shows it.
fn footprint() -> u64 {
    // SAFETY: zeros are a valid value, and the room has the form that is asked for.
    unsafe {
        let mut info: libc::rusage_info_v0 = std::mem::zeroed();
        let room = (&raw mut info).cast();
        let failed = libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V0, room);
        assert_eq!(failed, 0);
        info.ri_phys_footprint
    }
}

/// Every byte is written, because a page that nobody has touched does not count.
fn pieces(count: usize, size: impl Fn(usize) -> usize) -> Vec<Vec<u8>> {
    (0..count).map(|at| vec![1; size(at)]).collect()
}

#[test]
#[ignore = "measures memory"]
fn what_is_left_after_a_window() {
    let mb = |bytes: u64| bytes as f64 / 1e6;
    // The three rounds of a kind stand for a window that opens three times.
    for (kind, small, large) in [
        ("small", 40_000, 0),
        ("large", 0, 4),
        ("small and large", 40_000, 4),
    ] {
        for round in 1..=3 {
            let before = footprint();
            // From 16 to 527 bytes, about 11 MB in all.
            let mut texts = pieces(small, |at| 16 + at * 7919 % 512);
            // Pictures of the window, 2 MB each.
            let pictures = pieces(large, |_| 2_000_000);
            let open = footprint();
            // What the program keeps lies between what the window used.
            let mut at = 0;
            texts.retain(|_| {
                at += 1;
                at % 100 == 0
            });
            drop(pictures);
            let closed = footprint();
            std::thread::sleep(Duration::from_secs(2));
            let later = footprint();
            let started = Instant::now();
            // SAFETY: only takes what is free.
            let said = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
            let took = started.elapsed();
            println!(
                "{kind}, round {round}: before {:.1} MB, open {:.1}, closed {:.1}, 2 s later {:.1}, \
                 after the call {:.1} (it says {:.1} and took {took:?})",
                mb(before),
                mb(open),
                mb(closed),
                mb(later),
                mb(footprint()),
                mb(said as u64),
            );
            drop(texts);
        }
    }
}
