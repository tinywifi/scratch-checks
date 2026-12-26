#![cfg(any(windows, target_os = "macos"))]

use hoardling_sys::http::{HttpError, get};

const PAGE: &str = "https://github.com/robots.txt";

fn fetch(url: &str, max: u64) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    get(url, max, &mut out).map(|()| out)
}

#[test]
#[ignore = "needs the internet"]
fn real_https_request() {
    #[cfg(windows)]
    let before = windows::Snapshot::take();
    #[cfg(windows)]
    assert!(!before.has("winhttp.dll"), "loaded before the first use");

    // Without a connection there is nothing to keep the library in memory.
    assert!(fetch("https://", 100).is_err());
    #[cfg(windows)]
    assert!(!windows::Snapshot::take().has("winhttp.dll"), "not let go");

    let page = fetch(PAGE, 1024 * 1024).unwrap();
    assert!(String::from_utf8_lossy(&page).contains("User-agent"));
    #[cfg(windows)]
    windows::Snapshot::take().print_since(&before, "after one request");

    let cut = fetch(PAGE, 100);
    assert!(matches!(cut, Err(HttpError::TooLarge)), "{cut:?}");

    // Loading and letting go again must hold up, not only the first time.
    for _ in 0..10 {
        fetch(PAGE, 1024 * 1024).unwrap();
    }
    #[cfg(windows)]
    windows::Snapshot::take().print_since(&before, "after 12 requests");

    // Any error will do, since these sites may be down. The real one is printed. The first one
    // passes every request on to plain http.
    for url in [
        "https://http.badssl.com/",
        "https://expired.badssl.com/",
        "https://wrong.host.badssl.com/",
    ] {
        let result = fetch(url, 1024 * 1024).map(|page| page.len());
        println!("{url}: {result:?}");
        assert!(result.is_err(), "{url}");
    }
}

#[cfg(windows)]
mod windows {
    use std::collections::BTreeSet;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::ProcessStatus::{
        K32EnumProcessModules, K32GetModuleBaseNameW, K32GetProcessMemoryInfo,
        PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    pub struct Snapshot {
        modules: BTreeSet<String>,
        private_kib: usize,
    }

    impl Snapshot {
        pub fn take() -> Snapshot {
            let mut handles = [HMODULE::default(); 512];
            let mut needed = 0u32;
            let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
            let mut modules = BTreeSet::new();
            // SAFETY: every size passed is the size of the buffer beside it.
            unsafe {
                let process = GetCurrentProcess();
                K32EnumProcessModules(
                    process,
                    handles.as_mut_ptr(),
                    size_of_val(&handles) as u32,
                    &mut needed,
                )
                .unwrap();
                for handle in &handles[..needed as usize / size_of::<HMODULE>()] {
                    let mut name = [0u16; 260];
                    let len = K32GetModuleBaseNameW(process, Some(*handle), &mut name) as usize;
                    modules.insert(String::from_utf16_lossy(&name[..len]).to_lowercase());
                }
                K32GetProcessMemoryInfo(
                    process,
                    (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
                    size_of_val(&memory) as u32,
                )
                .unwrap();
            }
            Snapshot {
                modules,
                private_kib: memory.PrivateUsage / 1024,
            }
        }

        pub fn has(&self, module: &str) -> bool {
            self.modules.contains(module)
        }

        pub fn print_since(&self, before: &Snapshot, when: &str) {
            let left: Vec<&String> = self.modules.difference(&before.modules).collect();
            println!(
                "{when}: private bytes {} KiB, was {} KiB; still loaded: {left:?}",
                self.private_kib, before.private_kib
            );
        }
    }
}
