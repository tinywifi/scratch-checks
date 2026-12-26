//! First start holds a trial binding until Start. Look uses the same controls with live settings.
use super::system_keys::Registry;
use super::{View, WIN_V, WINDOW_KEY, dress};
use crate::hotkeys;
use crate::keys::Stroke;
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::screens::{Head, Page};
use crate::settings::{Accent, Look, Settings, Theme as Mode};
use crate::{Clips, KeyHint, KeyList, MainWindow, Screen, Start, Theme};
use slint::{ComponentHandle, Image, LogicalSize, Model, ModelRc, SharedString, Timer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

const LOOKS: [Look; 6] = [
    Look::Inset,
    Look::Menu,
    Look::Still,
    Look::Glide,
    Look::Sheet,
    Look::Workbench,
];
const MODES: [Mode; 3] = [Mode::System, Mode::Light, Mode::Dark];
const SUGGESTION: &str = "Alt+Shift+V";

impl View {
    pub fn first_start(&self) {
        self.first.set(true);
    }
}

#[derive(Default)]
pub(crate) struct Setup {
    draft: RefCell<Settings>,
    old: RefCell<Accent>,
    chord: RefCell<String>,
    down: RefCell<String>,
    trial: Cell<Option<u32>>,
    pictures: Timer,
    drawn: Cell<Option<(usize, Mode)>>,
    first: Cell<bool>,
}

fn caps(name: &str) -> ModelRc<SharedString> {
    ModelRc::from(
        name.split('+')
            .map(SharedString::from)
            .collect::<Vec<_>>()
            .as_slice(),
    )
}

impl Setup {
    fn release(&self, v: &View) {
        if let Some(id) = self.trial.take() {
            if let Err(e) = v.platform.clear_hotkey(id) {
                v.tell(Cause::NotDone, &e.to_string());
            }
            if id == WIN_V
                && let Err(e) = v.platform.give_back_win_v()
            {
                v.tell(Cause::WinVNotChanged, &crate::startup::win_v_failed(&e));
            }
        }
    }
    fn reset(&self, v: &View, w: &MainWindow) {
        self.release(v);
        self.down.take();
        self.chord.replace(SUGGESTION.into());
        let s = w.global::<Start>();
        s.set_error(Default::default());
        s.set_held(Default::default());
        s.set_free(false);
        s.set_takeover(false);
        s.set_choosing(false);
        s.set_caps(caps(&s.get_suggestion()));
        w.global::<KeyList>().set_recording("hotkey".into());
        self.clear_images(w);
    }

    fn choose(&self, v: &Rc<View>, w: &MainWindow, keys: &str) {
        let s = w.global::<Start>();
        s.set_error(Default::default());
        s.set_shortcut(keys.replace('+', " + ").into());
        s.set_choosing(true);
        w.global::<KeyList>().set_recording(Default::default());
        w.window().set_size(LogicalSize::new(1120., 686.));
        self.paint(v, w);
    }

    fn accept(&self, v: &Rc<View>, w: &MainWindow, suggestion: bool) {
        let s = w.global::<Start>();
        if !self.first.get() || s.get_choosing() {
            return;
        }
        if suggestion {
            self.reset(v, w);
        }
        let chord = self.chord.borrow().clone();
        let name = hotkeys::localized(&hotkeys::name(&chord, |_| None), &v.lang());
        let win = chord == "Win+V";
        let id = if win { WIN_V } else { WINDOW_KEY };
        if win && !s.get_takeover() {
            s.set_takeover(true);
            return;
        }
        let result = if win {
            if let Err(e) = v.platform.take_win_v() {
                s.set_takeover(false);
                let said = crate::startup::win_v_failed(&e);
                s.set_error(v.lang().english(&said).as_ref().into());
                return;
            }
            v.platform.set_hotkey(id, &chord).map_err(|e| {
                if let Err(err) = v.platform.give_back_win_v() {
                    v.tell(Cause::WinVNotChanged, &crate::startup::win_v_failed(&err));
                }
                match e {
                    hoardling_sys::Error::Hotkey(_, hoardling_sys::HotkeyProblem::Taken) => {
                        hotkeys::Refusal::OtherProgram { keys: name.clone() }
                    }
                    _ => hotkeys::Refusal::Unsupported,
                }
            })
        } else {
            hotkeys::Hotkeys::default()
                .set(&Registry(&*v.platform), hotkeys::Target::Window, &chord)
                .map(|_| ())
        };
        if let Err(e) = result {
            s.set_takeover(false);
            let message = match e {
                hotkeys::Refusal::OtherProgram { .. } => {
                    v.lang().say("setup.taken", &[("key", &name)])
                }
                why => why.sentence(&v.lang()),
            };
            s.set_error(message.into());
            return;
        }
        self.trial.set(Some(id));
        s.set_free(true);
        self.choose(v, w, &name);
    }

    fn back(&self, v: &Rc<View>, w: &MainWindow) {
        if !self.first.get() {
            return v.go(Screen::Settings, "");
        }
        let s = w.global::<Start>();
        if s.get_choosing()
            || s.get_takeover()
            || !s.get_error().is_empty()
            || s.get_held().row_count() > 0
        {
            self.reset(v, w);
            w.window().set_size(LogicalSize::new(800., 550.));
        } else {
            v.close();
        }
    }

    fn finish(&self, v: &Rc<View>, w: &MainWindow) {
        if !self.first.get() || !w.global::<Start>().get_choosing() {
            return;
        }
        let mut settings = self.draft.borrow().clone();
        settings.win_v = self.trial.get() == Some(WIN_V);
        settings.hotkey = if self.trial.get() == Some(WINDOW_KEY) {
            self.chord.borrow().clone()
        } else {
            String::new()
        };
        if !v.save_settings(settings) {
            return;
        }
        self.trial.take();
        self.first.set(false);
        v.first.set(false);
        // The system has these keys already, and now the table learns of them.
        v.look_after_keys();
        v.go(Screen::Clips, "");
        v.later(|view| {
            if view.shown() == Screen::Clips
                && let Some(w) = view.window()
            {
                w.window()
                    .set_size(size(view.settings().look, w.global::<Theme>().get_scale()));
                crate::shape::follow_history(&w);
            }
        });
    }

    fn change(&self, v: &Rc<View>, w: &MainWindow, change: impl FnOnce(&mut Settings)) {
        let mut settings = if self.first.get() {
            self.draft.borrow().clone()
        } else {
            v.settings()
        };
        let old = settings.clone();
        change(&mut settings);
        if settings == old {
            return;
        }
        self.draft.replace(settings.clone());
        if !self.first.get() {
            v.change_settings(settings);
        }
        self.paint(v, w);
    }
}

fn import(v: &Rc<View>) {
    v.go(Screen::Transfer, "ditto");
}

impl Page for Setup {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.settings", &[]))
    }
    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        vec![]
    }
    fn hide(&self, v: &Rc<View>, w: &MainWindow) {
        self.release(v);
        self.clear_images(w);
        w.global::<KeyList>().set_recording(Default::default());
    }
    fn leave(&self, v: &Rc<View>, w: &MainWindow) {
        self.hide(v, w);
        if self.first.get() {
            v.theme_fault(dress(w, &v.settings(), &v.lang()));
        }
    }
    fn show(self: Rc<Self>, v: &Rc<View>, w: &MainWindow, _: &str) {
        let s = w.global::<Start>();
        let lang = v.lang();
        s.on_say(move |id| lang.say(&format!("setup.{id}"), &[]).into());
        let lang = v.lang();
        s.on_with_key(move |id, key| {
            lang.say(&format!("setup.{id}"), &[("key", key.as_str())])
                .into()
        });
        self.first.set(v.shown() == Screen::Start);
        s.set_dark(w.global::<Theme>().get_dark());
        s.set_suggestion(
            hotkeys::localized(&hotkeys::name(SUGGESTION, |_| None), &v.lang()).into(),
        );
        self.draft.replace(v.settings());
        let weak = Rc::downgrade(v);
        let serial = v.serial(&*self).unwrap();
        let with = move |f: &dyn Fn(&Self, &Rc<View>, &MainWindow)| {
            if let Some(v) = weak.upgrade()
                && let Some(page) = v.still_open::<Self>(serial)
                && let Some(w) = v.window()
            {
                f(&page, &v, &w)
            }
        };
        let call = with.clone();
        s.on_back(move || call(&Self::back));
        let call = with.clone();
        s.on_choose_look(move |i| {
            call(&|p, v, w| {
                if let Some(look) = LOOKS.get(i as usize) {
                    p.change(v, w, |x| x.look = *look)
                }
            })
        });
        let call = with.clone();
        s.on_choose_mode(move |i| {
            call(&|p, v, w| {
                if let Some(mode) = MODES.get(i as usize) {
                    p.change(v, w, |x| x.theme = *mode)
                }
            })
        });
        let call = with.clone();
        s.on_choose_slips(move |on| call(&|p, v, w| p.change(v, w, |x| x.paper_slips = on)));
        let call = with.clone();
        s.on_remember_accent(move || {
            call(&|p, _, _| {
                p.old.replace(p.draft.borrow().accent.clone());
            })
        });
        let call = with.clone();
        s.on_restore_accent(move || {
            call(&|p, v, w| p.change(v, w, |x| x.accent = p.old.borrow().clone()))
        });
        let call = with.clone();
        s.on_choose_accent(move |i| {
            call(&|p, v, w| {
                p.change(v, w, |x| {
                    x.accent = match i {
                        0 => Accent::Default,
                        1..=8 => Accent::Colour(Accent::DYES[i as usize - 1].0.into()),
                        9 => Accent::System,
                        _ => return,
                    }
                })
            })
        });
        let call = with.clone();
        s.on_custom(move |hex| {
            let code = hex.strip_prefix('#').unwrap_or(&hex);
            if code.len() == 6 && code.bytes().all(|c| c.is_ascii_hexdigit()) {
                call(&|p, v, w| p.change(v, w, |x| x.accent = Accent::Colour(format!("#{code}"))));
                true
            } else {
                false
            }
        });
        if !self.first.get() {
            self.paint(v, w);
            return;
        }
        self.reset(v, w);
        s.set_login(false);
        s.set_ditto(crate::transfer_work::ditto_available());
        w.window().set_size(LogicalSize::new(800., 550.));
        let call = with.clone();
        s.on_edit_key(move |chord| {
            call(&|p, v, w| {
                p.reset(v, w);
                let s = w.global::<Start>();
                match crate::keymap::global_hotkey(&chord) {
                    Ok(key) => {
                        let win = !cfg!(target_os = "macos") && key.chord == "Cmd+V";
                        s.set_takeover(win);
                        s.set_caps(caps(&hotkeys::localized(
                            &hotkeys::name(&key.chord, |_| None),
                            &v.lang(),
                        )));
                        p.chord
                            .replace(if win { "Win+V".into() } else { key.chord });
                    }
                    Err(_) => s.set_error(v.lang().say("setup.invalid", &[]).into()),
                }
            })
        });
        let call = with.clone();
        s.on_use_shortcut(move |retry| call(&|p, v, w| p.accept(v, w, retry)));
        let call = with.clone();
        s.on_no_shortcut(move || {
            call(&|p, v, w| {
                p.release(v);
                p.choose(v, w, "");
            })
        });
        let call = with.clone();
        s.on_set_login(move |on| {
            call(&|p, _, w| {
                p.draft.borrow_mut().autostart = on;
                w.global::<Start>().set_login(on);
            })
        });
        let call = with.clone();
        s.on_import_ditto(move || call(&|_, v, _| import(v)));
        s.on_start(move || with(&Self::finish));
    }

    fn record(&self, v: &Rc<View>, w: &MainWindow, stroke: Stroke) -> bool {
        let s = w.global::<Start>();
        if !self.first.get() {
            return false;
        }
        if s.get_choosing() {
            return matches!(stroke, Stroke::Down { repeat: true, .. });
        }
        match stroke {
            Stroke::Up(code) => {
                s.set_held(Default::default());
                if !code.is_empty() && self.down.borrow().as_str() == code {
                    self.down.take();
                    if !s.get_takeover() {
                        self.accept(v, w, false);
                    }
                    return true;
                }
                false
            }
            Stroke::Down { mut press, repeat } => {
                if repeat {
                    return true;
                }
                match press.code {
                    "AltLeft" | "AltRight" => press.alt = true,
                    "ControlLeft" | "ControlRight" => press.ctrl = true,
                    "SuperLeft" | "SuperRight" | "MetaLeft" | "MetaRight" => press.meta = true,
                    "ShiftLeft" | "ShiftRight" => press.shift = true,
                    _ => {}
                }
                if !(press.ctrl || press.alt || press.meta) {
                    return false;
                }
                let Some(result) = hotkeys::record(press) else {
                    let keys = [
                        (press.ctrl, "Ctrl"),
                        (press.alt, "Alt"),
                        (press.shift, "Shift"),
                        (press.meta, "Cmd"),
                    ];
                    let name = keys
                        .iter()
                        .filter_map(|(on, k)| on.then_some(*k))
                        .collect::<Vec<_>>()
                        .join("+");
                    s.set_held(caps(&hotkeys::localized(
                        &hotkeys::name(&name, |_| None),
                        &v.lang(),
                    )));
                    return true;
                };
                self.reset(v, w);
                if let Ok(key) = result {
                    let win = !cfg!(target_os = "macos") && key.chord == "Cmd+V";
                    s.set_takeover(win);
                    self.chord
                        .replace(if win { "Win+V".into() } else { key.chord });
                    self.down.replace(press.code.into());
                    s.set_caps(caps(&hotkeys::localized(&key.name, &v.lang())));
                } else {
                    s.set_error(v.lang().say("setup.invalid", &[]).into());
                }
                true
            }
        }
    }
}

fn size(look: Look, scale: f32) -> LogicalSize {
    let size = crate::opening::normal(crate::themes::look_name(look), scale.into());
    LogicalSize::new(size.width as f32, size.height as f32)
}

impl Setup {
    fn clear_images(&self, w: &MainWindow) {
        self.pictures.stop();
        self.drawn.take();
        let s = w.global::<Start>();
        s.set_front(Image::default());
        s.set_left(Image::default());
        s.set_right(Image::default());
        s.set_sizes(Default::default());
    }

    fn paint(&self, v: &Rc<View>, w: &MainWindow) {
        let settings = self.draft.borrow();
        let s = w.global::<Start>();
        if self.first.get() {
            v.theme_fault(dress(w, &settings, &v.lang()));
        }
        let t = w.global::<Theme>();
        let index = LOOKS.iter().position(|&l| l == settings.look).unwrap();
        let colour = t.get_accent();
        s.set_dark(t.get_dark());
        s.set_original(t.get_original());
        s.set_hex(format!("#{:06X}", colour.as_argb_encoded() & 0xffffff).into());
        s.set_look(index as i32);
        s.set_mode(MODES.iter().position(|&m| m == settings.theme).unwrap() as i32);
        s.set_slips(settings.paper_slips);
        s.set_accent(match &settings.accent {
            Accent::Default => 0,
            Accent::System => 9,
            Accent::Colour(name) => Accent::DYES
                .iter()
                .position(|(id, _)| id == name)
                .map_or(10, |i| i as i32 + 1),
        });
        let ids = [index, (index + 5) % 6, (index + 1) % 6];
        let scale = t.get_scale();
        s.set_sizes(
            ids.map(|i| {
                let size = size(LOOKS[i], scale);
                crate::PictureSize {
                    width: size.width,
                    height: size.height,
                }
            })
            .into(),
        );
        let old = self.drawn.replace(Some((index, settings.theme)));
        let count = if old == Some((index, settings.theme))
            && s.get_left().size().width > 0
            && s.get_right().size().width > 0
        {
            1
        } else {
            3
        };
        if count == 3 {
            s.set_left(Image::default());
            s.set_right(Image::default());
        }
        s.set_front(Image::default());
        let serial = v.serial(self).unwrap();
        let weak = Rc::downgrade(v);
        let mut next = 0;
        self.pictures.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(12),
            move || {
                let Some(v) = weak.upgrade() else { return };
                let Some(page) = v.still_open::<Self>(serial) else {
                    return;
                };
                let Some(w) = v.window() else { return };
                let mut style = page.draft.borrow().clone();
                style.look = LOOKS[ids[next]];
                if next != 0 {
                    style.accent = Accent::Default;
                }
                let s = w.global::<Start>();
                match picture(&style, &v.lang(), scale) {
                    Ok(image) => match next {
                        0 => s.set_front(image),
                        1 => s.set_left(image),
                        _ => s.set_right(image),
                    },
                    Err(e) => {
                        page.pictures.stop();
                        v.tell(Cause::NotDone, &e.to_string());
                        return;
                    }
                }
                next += 1;
                if next == count {
                    page.pictures.stop();
                }
            },
        );
    }
}

fn picture(settings: &Settings, lang: &Lang, scale: f32) -> Result<Image, slint::PlatformError> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    let buffer = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let w = MainWindow::new_with_existing_window(&buffer)?;
    dress(&w, settings, lang);
    buffer.set_size(size(settings.look, scale));
    let clips = w.global::<Clips>();
    clips.on_wrap_code(crate::cues::wrap_code);
    clips.on_backwards(crate::shape::backwards);
    clips.set_away(false);
    let sample = lang.say("setup.sample", &[]);
    let notes = lang.say("setup.meeting", &[]);
    let lines = [
        sample.as_str(),
        "fn retry<T, E>(mut task: impl FnMut() -> Result<T, E>)",
        "#2F6F62",
        "https://example.org/",
        "960 × 600",
        "notes.pdf",
        "09:30 – 11:00",
        &notes,
        "2026-04-23",
        "12 × 48",
        "v1.4.2",
        "15:00",
    ];
    let mut rows = Vec::new();
    for (i, text) in lines.iter().enumerate() {
        let mut row = crate::ClipRow {
            id: (i + 1).to_string().into(),
            line: (*text).into(),
            source: "Hoardling".into(),
            kind: crate::PreviewKind::Prose,
            ..Default::default()
        };
        if i == 1 {
            row.kind = crate::PreviewKind::Code;
        }
        if i == 2 {
            row.kind = crate::PreviewKind::Colour;
            row.colour = slint::Color::from_rgb_u8(47, 111, 98);
        }
        if settings.paper_slips {
            row.slips = ModelRc::new(slint::VecModel::from(crate::rows::slips(text)));
        }
        crate::cues::set_age(&mut row, Duration::from_secs(i as u64 * 180), lang);
        rows.push(row);
    }
    w.set_rows(ModelRc::new(slint::VecModel::from(rows)));
    w.set_count("12".into());
    w.set_selected(0);
    w.set_preview(crate::PreviewData {
        kind: crate::PreviewKind::Prose,
        text: sample.into(),
        source: "Hoardling".into(),
        ..Default::default()
    });
    clips.set_places(ModelRc::new(slint::VecModel::from(super::places(
        vec![],
        lang,
    ))));
    w.window().take_snapshot().map(Image::from_rgba8)
}
