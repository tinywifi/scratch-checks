#![cfg(target_os = "macos")]

use hoardling_sys::macos::ocr::recognise;
use std::io::Write;
use std::process::Command;

const TWO_LINES: &[u8] = include_bytes!("fixtures/two_lines.png");

unsafe extern "C" {
    fn mach_task_self() -> u32;
    fn task_info(task: u32, flavor: u32, info: *mut u64, count: *mut u32) -> i32;
}

const TASK_VM_INFO: u32 = 22;

// Measured on macOS 26: 1.8 MB before the first call and 96 MB after it.
const SMALL: u64 = 8_000_000;

// Returns (resident bytes, physical footprint bytes).
fn memory() -> (u64, u64) {
    let mut info = [0u64; 64];
    let mut count = (info.len() * 2) as u32;
    // SAFETY: the buffer is larger than any task_vm_info revision and count says so.
    let status = unsafe {
        task_info(
            mach_task_self(),
            TASK_VM_INFO,
            info.as_mut_ptr(),
            &mut count,
        )
    };
    assert_eq!(status, 0, "task_info failed");
    // task_vm_info: resident_size is at byte 16, phys_footprint at byte 144.
    assert!(
        count as usize * 4 >= 152,
        "task_info left out the footprint"
    );
    (info[2], info[18])
}

fn footprint(label: &str) -> u64 {
    let (resident, footprint) = memory();
    let line = format!(
        "ocr memory {label}: resident {:.1} MB, footprint {:.1} MB\n",
        resident as f64 / 1e6,
        footprint as f64 / 1e6
    );
    // Written to the raw handle so the test harness does not swallow it.
    let _ = std::io::stderr().write_all(line.as_bytes());
    footprint
}

// AppKit loads Vision at start on macOS 26, so its presence says nothing. Its memory does.
// No other test here may use Vision, because that memory is never given back.
#[test]
fn memory_stays_small_until_first_use() {
    let before = footprint("before first call");
    assert!(before < SMALL, "{before} bytes in use before any call");

    let text = recognise(TWO_LINES).expect("recognise should work");
    assert!(!text.is_empty());

    let after = footprint("after first call");
    assert!(after > SMALL, "the limit is too high to notice Vision");
    assert!(recognise(TWO_LINES).is_ok());
    footprint("after second call");
}

#[test]
fn vision_is_not_linked_directly() {
    let program = std::env::current_exe().expect("the test knows its own path");
    let output = Command::new("otool")
        .arg("-L")
        .arg(program)
        .output()
        .expect("otool comes with the linker");
    let linked = String::from_utf8_lossy(&output.stdout);
    assert!(linked.contains("/AppKit.framework/"), "{linked}");
    assert!(!linked.contains("/Vision.framework/"), "{linked}");
}
