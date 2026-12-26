use super::{Head, Page};
use crate::lang::Lang;
use crate::view::View;
use crate::{KeyHint, MainWindow};
use slint::ComponentHandle;
use std::rc::Rc;

pub struct Unlock;

impl Page for Unlock {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.unlock", &[]))
    }

    fn show(self: Rc<Self>, _: &Rc<View>, _: &MainWindow, _: &str) {}

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        window.global::<crate::Unlock>().invoke_leave();
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }

    fn escape(&self, window: &MainWindow) -> bool {
        window.global::<crate::Unlock>().invoke_escape()
    }
}
