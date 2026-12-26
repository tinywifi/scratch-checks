use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(120);

/// Something a feature needs while it is in use, such as a loaded library. Built on first use,
/// dropped after two idle minutes or when the feature is switched off.
pub struct OnDemand<T, E> {
    make: Box<dyn FnMut() -> Result<T, E> + Send>,
    live: Option<(T, Instant)>,
}

impl<T, E> OnDemand<T, E> {
    pub fn new(make: impl FnMut() -> Result<T, E> + Send + 'static) -> Self {
        OnDemand {
            make: Box::new(make),
            live: None,
        }
    }

    pub fn get(&mut self, now: Instant) -> Result<&mut T, E> {
        let value = match self.live.take() {
            Some((value, _)) => value,
            None => (self.make)()?,
        };
        Ok(&mut self.live.insert((value, now)).0)
    }

    /// The owner calls this now and then while something is live.
    pub fn sweep(&mut self, now: Instant) {
        let idle = |(_, used): &mut (T, Instant)| now.duration_since(*used) >= IDLE;
        self.live.take_if(idle);
    }

    pub fn off(&mut self) {
        self.live = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn counted() -> (OnDemand<Arc<()>, String>, Arc<AtomicU32>) {
        let built = Arc::new(AtomicU32::new(0));
        let count = built.clone();
        let feature = OnDemand::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(Arc::new(()))
        });
        (feature, built)
    }

    #[test]
    fn idle_feature_is_dropped() {
        let (mut feature, built) = counted();
        let start = Instant::now();
        assert_eq!(built.load(Ordering::Relaxed), 0);

        let live = Arc::downgrade(feature.get(start).unwrap());
        feature.sweep(start + IDLE - Duration::from_secs(1));
        assert!(live.upgrade().is_some());

        // Using it starts the two minutes again.
        feature.get(start + IDLE).unwrap();
        feature.sweep(start + IDLE + Duration::from_secs(1));
        assert!(live.upgrade().is_some());
        assert_eq!(built.load(Ordering::Relaxed), 1);

        feature.sweep(start + 2 * IDLE);
        assert!(live.upgrade().is_none());
        feature.get(start + 3 * IDLE).unwrap();
        assert_eq!(built.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn switching_off_drops_at_once() {
        let (mut feature, _) = counted();
        let live = Arc::downgrade(feature.get(Instant::now()).unwrap());
        feature.off();
        assert!(live.upgrade().is_none());
    }

    #[test]
    fn a_failure_is_tried_again() {
        let mut tries = 0;
        let mut feature = OnDemand::new(move || {
            tries += 1;
            if tries == 1 { Err("not yet") } else { Ok(5) }
        });
        assert_eq!(feature.get(Instant::now()), Err("not yet"));
        assert_eq!(feature.get(Instant::now()), Ok(&mut 5));
    }
}
