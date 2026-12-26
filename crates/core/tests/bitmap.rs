// What the conversion of a large bitmap costs. The allocator counts for the whole program, so
// these are the only tests in it.

use hoardling_core::windows_formats::dib_to_png;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator as it is.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = IN_USE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(now, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(memory, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

static TURN: Mutex<()> = Mutex::new(());

/// The picture and the most memory that was in use for it, without the bitmap.
fn convert(dib: &[u8]) -> (Vec<u8>, usize) {
    let before = IN_USE.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    let png = dib_to_png(dib, 64 << 20).unwrap();
    (png, MOST.load(Ordering::Relaxed) - before)
}

/// As the system makes it of a screenshot: 32 bits, and an alpha byte that is always 0. It has
/// lines of made-up letters on white, and noise on every fourth part of the width.
fn screenshot(wide: usize, high: usize) -> Vec<u8> {
    let mut dib = vec![0; 124];
    let fields = [
        (0, 124),
        (4, wide as u32),
        (8, high as u32),
        (12, 1 | 32 << 16),
        (16, 3),
        (40, 0x00FF_0000),
        (44, 0x0000_FF00),
        (48, 0x0000_00FF),
        (52, 0xFF00_0000),
    ];
    for (at, value) in fields {
        dib[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mix = |value: usize| (value.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as u8;
    dib.reserve(wide * high * 4);
    for y in 0..high {
        for x in 0..wide {
            let letter = mix(x / 10 + y / 24 * 1000);
            let [across, down] = [x % 10, y % 24];
            let strokes = [
                (1..3).contains(&across),
                (6..8).contains(&across),
                down < 2,
                (6..8).contains(&down),
                (12..14).contains(&down),
            ];
            let mut strokes = strokes.iter().enumerate();
            let is_ink = across < 8
                && down < 14
                && strokes.any(|(bit, is_here)| *is_here && letter >> bit & 1 == 1);
            let is_photo = x * 4 / wide == 3;
            let grey = match (is_photo, is_ink) {
                (true, _) => (x / 32 + y / 32) as u8 / 2 + mix(x + y * wide) % 6,
                (false, true) => 30,
                (false, false) => 255,
            };
            dib.extend([grey, grey, grey, 0]);
        }
    }
    dib
}

#[test]
fn a_bitmap_needs_little_memory_beside_its_png() {
    let _turn = TURN.lock().unwrap();
    let dib = screenshot(1600, 600);
    let (png, most) = convert(&dib);
    // While the result grows there are two of it, and the second is twice as large.
    let room = 3 * png.len() + (1 << 20);
    assert!(room < dib.len(), "the test needs a picture that packs well");
    assert!(most < room, "{most} bytes for a PNG of {}", png.len());
}

/// `cargo test --release -p hoardling-core --features windows-formats --test bitmap -- --ignored
/// --nocapture`
#[test]
#[ignore = "measures time and memory"]
fn what_three_4k_screens_cost() {
    let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let dib = screenshot(3 * 3840, 2160);
    let started = Instant::now();
    let (png, most) = convert(&dib);
    let took = started.elapsed();
    let mb = |bytes: usize| bytes as f64 / 1e6;
    println!(
        "bitmap {:.1} MB, PNG {:.1} MB, {:.1} MB more in use at most, {} ms",
        mb(dib.len()),
        mb(png.len()),
        mb(most),
        took.as_millis()
    );
}
