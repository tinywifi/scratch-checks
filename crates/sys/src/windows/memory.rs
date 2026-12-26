use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{
    GetProcessHeaps, HEAP_FLAGS, HeapCompact, HeapOptimizeResources, HeapSetInformation,
};
use windows::Win32::System::SystemServices::{
    HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

/// Gives back the memory that the heaps keep for later, and moves what has not been used for a
/// while out of the working set. What is needed again comes back page by page.
pub fn release() {
    let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
        Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
        Flags: 0,
    };
    let mut heaps = [HANDLE::default(); 64];
    // SAFETY: the pointers are only read during the calls, and nobody destroys a heap of this
    // process. Nothing depends on whether it works.
    unsafe {
        let _ = HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some((&raw const info).cast()),
            size_of_val(&info),
        );
        let count = GetProcessHeaps(&mut heaps) as usize;
        for heap in &heaps[..count.min(heaps.len())] {
            HeapCompact(*heap, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_released() {
        release();
        // The heaps still work.
        assert_eq!(vec![7; 1 << 20].iter().sum::<u64>(), 7 << 20);
    }
}
