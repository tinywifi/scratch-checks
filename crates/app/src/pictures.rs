use crate::preview::Picture;
use crate::worker::Job;
use hoardling_core::ClipId;
use slint::Image;
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;

/// More than a window shows at once. On a screen with two pixels for one, each takes up to 660 KB.
const MOST: usize = 64;

/// The pictures of the image clips in the list. The worker makes one when its row is shown for the
/// first time.
pub struct Pictures {
    jobs: Sender<Job>,
    scale: Cell<f32>,
    held: RefCell<Held>,
}

#[derive(Default)]
struct Held {
    /// The large one and the small one, or none for a clip that turned out to be no image.
    made: VecDeque<(ClipId, Option<(Image, Image)>)>,
    asked: HashSet<ClipId>,
    /// Once it is gone, the worker leaves out what is still waiting.
    wanted: Arc<()>,
}

impl Pictures {
    pub fn new(jobs: Sender<Job>) -> Pictures {
        Pictures {
            jobs,
            scale: Cell::new(1.0),
            held: RefCell::default(),
        }
    }

    /// How many pixels a logical one has.
    pub fn set_scale(&self, scale: f32) {
        if self.scale.replace(scale) != scale {
            self.clear();
        }
    }

    /// `None` while it is being made.
    pub fn get(&self, id: ClipId, large: bool) -> Option<Image> {
        let mut held = self.held.borrow_mut();
        if let Some((_, made)) = held.made.iter().find(|(of, _)| *of == id) {
            let one = made.as_ref();
            let one = one.map(|(open, closed)| if large { open } else { closed });
            return Some(one.cloned().unwrap_or_default());
        }
        if held.asked.insert(id) {
            let _ = self.jobs.send(Job::Picture {
                id,
                scale: self.scale.get(),
                wanted: Arc::downgrade(&held.wanted),
            });
        }
        None
    }

    pub fn put(&self, id: ClipId, picture: Option<Picture>) {
        let mut held = self.held.borrow_mut();
        // Otherwise it comes from before `clear`.
        if !held.asked.remove(&id) {
            return;
        }
        let images = |p: Picture| (Image::from_rgba8(p.large), Image::from_rgba8(p.small));
        held.made.push_back((id, picture.map(images)));
        if held.made.len() > MOST {
            held.made.pop_front();
        }
    }

    pub fn clear(&self) {
        self.held.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::Picture;
    use slint::SharedPixelBuffer;
    use std::sync::mpsc;

    #[test]
    fn a_picture_is_asked_for_once_and_the_oldest_ones_go() {
        let (send, jobs) = mpsc::channel();
        let pictures = Pictures::new(send);
        let picture = || Picture {
            large: SharedPixelBuffer::new(8, 4),
            small: SharedPixelBuffer::new(4, 2),
        };
        assert!(pictures.get(ClipId(0), true).is_none());
        assert!(pictures.get(ClipId(0), false).is_none());
        assert_eq!(jobs.try_iter().count(), 1);
        pictures.put(ClipId(0), Some(picture()));
        let width = |large| pictures.get(ClipId(0), large).unwrap().size().width;
        assert_eq!((width(true), width(false)), (8, 4));
        for id in 1..=MOST as i64 {
            pictures.get(ClipId(id), true);
            pictures.put(ClipId(id), None);
        }
        assert_eq!(pictures.get(ClipId(1), true).unwrap().size().width, 0);
        assert!(pictures.get(ClipId(0), true).is_none());
    }

    #[test]
    fn nobody_waits_for_a_picture_after_the_window_was_closed() {
        let (send, jobs) = mpsc::channel();
        let pictures = Pictures::new(send);
        pictures.get(ClipId(1), true);
        let Ok(Job::Picture { wanted, .. }) = jobs.try_recv() else {
            panic!("not asked for");
        };
        assert!(wanted.upgrade().is_some());
        pictures.clear();
        assert!(wanted.upgrade().is_none());
        pictures.put(ClipId(1), None);
        assert!(pictures.get(ClipId(1), true).is_none());
    }
}
