// The text in `editor.slint`: what every key and button does to the draft, and what is said about it.
// `editor.rs` includes it for the app, and `tests/editor_screen.rs` for its own window, so it has no
// imports. `EditorWindow` is the window with the global.

fn feature(lang: &Lang, id: &str) -> Help {
    entry(id).map_or_else(Help::default, |entry| Help {
        label: lang.label(entry).into(),
        description: lang.text(entry).into(),
        cost: SharedString::default(),
    })
}

/// `program` is the other one that the text can be opened in.
fn words(lang: &Lang, program: &str) -> EditorWords {
    let say = |key: &str| {
        let say = |key: &str| lang.say(key, &[("program", program)]).into();
        Help {
            label: say(&format!("editor.{key}")),
            description: say(&format!("editor.{key}-text")),
            cost: SharedString::default(),
        }
    };
    EditorWords {
        text: say("text"),
        title: feature(lang, "set-title"),
        find: feature(lang, "find-replace"),
        wanted: say("wanted"),
        match_case: say("match-case"),
        previous: say("previous"),
        next: say("next"),
        replacement: say("replacement"),
        replace: say("replace"),
        replace_all: say("replace-all"),
        finish: say("finish"),
        keep: say("keep"),
        open: say("open"),
    }
}

/// What the clipboard is asked for. Another program can keep it waiting, so `answer` comes later.
enum Wish {
    Copy(String),
    Cut(String),
    Paste,
}

/// What the clipboard has done.
enum Answer {
    /// It has this text now, which can go from the draft.
    Cut(String),
    Paste(String),
}

/// The clip that is being edited.
struct Edited {
    lang: Arc<Lang>,
    draft: Draft,
    title: String,
    /// What the history has, or will have once it has done what it was sent.
    original: String,
    formatted: bool,
    /// The maximum size of a clip in bytes.
    most: u64,
    found: Find,
    wish: Option<Wish>,
    answers: Vec<Answer>,
}

impl Edited {
    fn new(text: &str, lang: Arc<Lang>) -> Edited {
        Edited {
            lang,
            draft: Draft::new(text),
            title: String::new(),
            original: text.into(),
            formatted: false,
            most: 64 << 20,
            found: Find::default(),
            wish: None,
            answers: Vec::new(),
        }
    }

    fn act(&mut self, editor: &Editor, what: EditorAct, page: i32) -> EditorPart {
        let selection = self.draft.selection();
        let wanted = editor.get_wanted();
        let mut go_from = None;
        match what {
            EditorAct::Show => {}
            EditorAct::Undo | EditorAct::Redo => {
                if what == EditorAct::Undo {
                    self.draft.undo();
                } else {
                    self.draft.redo();
                }
                self.tell(editor);
            }
            EditorAct::All => {
                self.draft.select(0, usize::MAX);
                return self.part();
            }
            EditorAct::Copy | EditorAct::Cut => {
                if !selection.is_empty() {
                    let text = self.draft.copied(selection);
                    self.wish = Some(match what {
                        EditorAct::Copy => Wish::Copy(text),
                        _ => Wish::Cut(text),
                    });
                }
                return self.part();
            }
            EditorAct::Paste => {
                self.wish = Some(Wish::Paste);
                return self.part();
            }
            EditorAct::Take => {
                self.take();
                self.tell(editor);
            }
            EditorAct::Before => self.draft.go(selection.start, false),
            EditorAct::After => self.draft.go(selection.end, false),
            EditorAct::Previous => {
                self.look(editor);
                go_from = self.found.previous(selection.start);
            }
            EditorAct::Next => {
                self.look(editor);
                go_from = self.found.next(selection.end);
            }
            EditorAct::Replace => {
                let (text, case) = (self.draft.text(), editor.get_match_case());
                let replacement = editor.get_replacement();
                let place = selection.clone();
                match edit_view::replace_one(text, place, &wanted, case, &replacement) {
                    Ok(Some((_, to))) => {
                        self.draft.change(selection, &replacement);
                        self.tell(editor);
                        go_from = self.found.next(to);
                    }
                    Ok(None) => {
                        self.look(editor);
                        go_from = self.found.next(selection.start);
                    }
                    Err(error) => editor.set_status(error.sentence(&self.lang).into()),
                }
            }
            EditorAct::ReplaceAll => {
                let (text, case) = (self.draft.text(), editor.get_match_case());
                match edit_view::replace_all(text, &wanted, case, &editor.get_replacement()) {
                    Ok((new, count)) => {
                        let cursor = self.draft.cursor();
                        self.draft.change(0..self.draft.text().len(), &new);
                        self.draft.go(cursor, false);
                        self.tell(editor);
                        editor.set_status(edit_view::replaced_sentence(count, &self.lang).into());
                    }
                    Err(error) => editor.set_status(error.sentence(&self.lang).into()),
                }
            }
        }
        if let Some(index) = go_from {
            let place = self.found.get(index).unwrap();
            self.draft.select(place.start, place.end);
            editor.set_status(self.found.status(Some(index), &self.lang).into());
        }
        self.view(self.draft.cursor(), page)
    }

    /// Does what the clipboard has answered.
    fn take(&mut self) {
        for answer in mem::take(&mut self.answers) {
            let selection = self.draft.selection();
            match answer {
                // Somebody can have marked something else since.
                Answer::Cut(text) if self.draft.copied(selection.clone()) == text => {
                    self.draft.change(selection, "");
                }
                Answer::Cut(_) => {}
                Answer::Paste(text) => self.draft.paste(&text),
            }
        }
    }

    fn view(&mut self, at: usize, page: i32) -> EditorPart {
        self.draft.show(at, usize::try_from(page).unwrap_or(0));
        self.part()
    }

    fn part(&self) -> EditorPart {
        let part = self.draft.part();
        EditorPart {
            text: self.draft.text()[part.clone()].into(),
            start: part.start as i32,
            end: part.end as i32,
            total: self.draft.text().len() as i32,
            anchor: self.draft.anchor() as i32,
            cursor: self.draft.cursor() as i32,
        }
    }

    /// Looks through the text again. A text of 1 MB takes a few milliseconds.
    fn look(&mut self, editor: &Editor) {
        self.found = edit_view::find(
            self.draft.text(),
            &editor.get_wanted(),
            editor.get_match_case(),
        );
        let nothing = editor.get_wanted().is_empty();
        let status = if nothing {
            String::new()
        } else {
            self.found.status(None, &self.lang)
        };
        editor.set_status(status.into());
    }

    /// Everything that is said about the text.
    fn tell(&mut self, editor: &Editor) {
        let text = self.draft.saved();
        editor.set_counts(edit_view::counts_line(&text, &self.lang).into());
        let save = edit_view::save(&self.original, &text, self.formatted, self.most);
        editor.set_note(save.warning(&self.lang).unwrap_or_default().into());
        if editor.get_finding() {
            self.look(editor);
        }
    }

    /// Another program has saved this.
    fn reload(&mut self, text: &str) {
        self.draft.reload(text);
        self.original = text.into();
    }
}

/// A place from the window, which is never below 0.
fn place(at: i32) -> usize {
    usize::try_from(at).unwrap_or(0)
}

/// The window and the clip, for the callbacks. They keep neither of them.
#[derive(Clone)]
struct Desk {
    window: slint::Weak<EditorWindow>,
    edited: std::rc::Weak<RefCell<Edited>>,
}

impl Desk {
    fn with<T: Default>(&self, work: impl FnOnce(&Editor, &mut Edited) -> T) -> T {
        let Some((window, edited)) = self.window.upgrade().zip(self.edited.upgrade()) else {
            return T::default();
        };
        work(&window.global::<Editor>(), &mut edited.borrow_mut())
    }
}

/// `wishes` gets what is meant for the clipboard. Nothing is borrowed then.
fn connect(window: &EditorWindow, edited: &Rc<RefCell<Edited>>, wishes: impl Fn(Wish) + 'static) {
    let editor = window.global::<Editor>();
    let desk = Desk {
        window: window.as_weak(),
        edited: Rc::downgrade(edited),
    };
    let at = desk.clone();
    editor.on_act(move |what, page| {
        let (part, wish) = at.with(|editor, edited| {
            let part = edited.act(editor, what, page);
            (part, edited.wish.take())
        });
        if let Some(wish) = wish {
            wishes(wish);
        }
        part
    });
    let at = desk.clone();
    editor.on_go(move |to, extend, page| {
        at.with(|_, edited| {
            edited.draft.go(place(to), extend);
            let cursor = edited.draft.cursor();
            edited.view(cursor, page)
        })
    });
    let at = desk.clone();
    editor.on_view(move |to, page| at.with(|_, edited| edited.view(place(to), page)));
    let at = desk.clone();
    editor.on_selected(move |anchor, cursor| {
        at.with(|_, edited| {
            edited.draft.select_in_part(place(anchor), place(cursor));
            edited.draft.is_far()
        })
    });
    let at = desk.clone();
    editor.on_typed(move |text, cursor| {
        at.with(|_, edited| {
            edited.draft.typed(&text, place(cursor));
            edited.draft.text().len() as i32
        })
    });
    let at = desk.clone();
    editor.on_rested(move || at.with(|editor, edited| edited.tell(editor)));
    let at = desk.clone();
    editor.on_searched(move || at.with(|editor, edited| edited.look(editor)));
    editor.on_titled(move || {
        desk.with(|editor, edited| edited.title = editor.get_title().into());
    });
}

/// Hands the window what the clipboard has done.
fn answer(window: &EditorWindow, edited: &RefCell<Edited>, answer: Answer) {
    edited.borrow_mut().answers.push(answer);
    let editor = window.global::<Editor>();
    editor.set_answers(editor.get_answers() + 1);
}
