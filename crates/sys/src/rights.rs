//! Administrator rights. Only Windows can give them to a program that asks.

use crate::Error;

#[cfg(windows)]
pub use crate::windows::elevate::{Starter, can_elevate};

#[cfg(not(windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Starter {
    Ended,
    StillRunning,
    NotOurs,
}

#[cfg(not(windows))]
pub fn can_elevate() -> bool {
    false
}

/// What the copy that started this one is doing, by its process id.
pub fn starter(id: u32) -> Starter {
    #[cfg(windows)]
    return crate::windows::elevate::wait_for_starter(id, std::time::Duration::ZERO);
    #[cfg(not(windows))]
    {
        let _ = id;
        Starter::Ended
    }
}

/// Whether the copy that was started has ended. Also no when Windows gave nothing to watch it by.
pub type Ended = Box<dyn Fn() -> Result<bool, Error>>;

/// Starts another copy with these arguments as administrator. The system asks the person first, and
/// it is `None` when they say no. Call it on the UI thread, which waits for the answer.
pub fn start_elevated(args: &[&str]) -> Result<Option<Ended>, Error> {
    #[cfg(windows)]
    {
        use crate::windows::elevate::{Asked, restart_elevated};
        Ok(match restart_elevated(args)? {
            Asked::Accepted(new) => Some(Box::new(move || {
                new.ended_within(std::time::Duration::ZERO)
            })),
            Asked::Declined => None,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err(Error::Os("only Windows starts a program again".into()))
    }
}
