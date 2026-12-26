use super::{Head, Page};
use crate::lang::Lang;
use crate::view::View;
use crate::{KeyHint, MainWindow};
use std::rc::Rc;

pub struct Scripts;

impl Page for Scripts {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.scripts", &[]))
    }

    fn show(self: Rc<Self>, _: &Rc<View>, _: &MainWindow, _: &str) {}

    fn leave(&self, _: &Rc<View>, _: &MainWindow) {}

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }
}
