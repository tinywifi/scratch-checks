// The text tools between the clip and `text.slint`. `text.rs` includes it for the app, and
// `tests/text_screen.rs` for its own frame, so it has no imports.

const SECTIONS: [(&str, &[&str]); 4] = [
    (
        "letters",
        &[
            "upper", "lower", "title", "sentence", "camel", "snake", "kebab", "invert", "ascii",
        ],
    ),
    (
        "spaces",
        &[
            "trim",
            "trim-lines",
            "collapse-spaces",
            "join-lines",
            "join-wrapped",
            "one-break",
            "two-breaks",
            "sort-lines",
            "unique-lines",
        ],
    ),
    (
        "paths",
        &[
            "slug",
            "forward-slashes",
            "back-slashes",
            "posix-path",
            "windows-path",
            "url-encode",
            "url-decode",
        ],
    ),
    (
        "codes",
        &[
            "pretty-json",
            "minify-json",
            "base64-encode",
            "base64-decode",
        ],
    ),
];
/// As many characters as anyone reads here. More would make every step through the list slow.
const SHOWN: usize = 10_000;

fn say(lang: &Lang, key: &str) -> SharedString {
    lang.say(&format!("text-tools.{key}"), &[]).into()
}

fn tool(id: &str) -> Option<Transform> {
    Transform::ALL.iter().copied().find(|tool| tool.id() == id)
}

fn entry(tool: Transform) -> &'static help::Entry {
    help::entry(&format!("text-{}", tool.id())).expect("every tool has an entry")
}

fn is_rtl(text: &str) -> bool {
    let first = text.chars().find(|c| c.is_alphabetic());
    first.is_some_and(|c| ('\u{590}'..'\u{900}').contains(&c))
}

/// The name in pieces, from the parts that matched, counted in characters.
fn pieces(name: &str, marks: &[Range<usize>]) -> Vec<NamePart> {
    let mut parts: Vec<NamePart> = Vec::new();
    for (at, letter) in name.chars().enumerate() {
        let found = marks.iter().any(|mark| mark.contains(&at));
        match parts.last_mut().filter(|part| part.found == found) {
            Some(part) => part.text.push_str(letter.encode_utf8(&mut [0; 4])),
            None => parts.push(NamePart {
                text: letter.to_string().into(),
                found,
            }),
        }
    }
    parts
}

fn why(lang: &Lang, error: &TransformError) -> String {
    let (key, line, column) = match *error {
        TransformError::InvalidJson { line, column } => ("json", line, column),
        TransformError::InvalidBase64 { line, column } => ("base64", line, column),
        TransformError::InvalidPercent { line, column } => ("percent", line, column),
        TransformError::UnclearPath { line, column } => ("path", line, column),
        TransformError::NoAscii { line } => ("letters", line, 0),
        TransformError::NotText => ("not-text", 0, 0),
        TransformError::JsonTooDeep { limit } => ("deep", limit, 0),
        TransformError::TooLarge { limit } => ("large", limit >> 20, 0),
    };
    let (line, column) = (line.to_string(), column.to_string());
    let values = [("line", &*line), ("limit", &*line), ("column", &*column)];
    lang.say(&format!("text-tools.error.{key}"), &values)
}

/// The ids of the own tools, as in the hotkeys. Only the settings file can hold two with the same
/// name, and the hotkeys know just the first of them.
fn own_ids(chains: &[TextChain]) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let ids = chains.iter().map(|chain| {
        let count = seen.entry(&chain.name).or_default();
        *count += 1;
        match count {
            1 => format!("text-chain:{}", chain.name),
            _ => format!("text-chain-{count}:{}", chain.name),
        }
    });
    ids.collect()
}

/// What stands on the right.
struct Shown {
    /// The clip that it was made from.
    text: String,
    steps: Vec<Transform>,
    /// All of it, also when the screen has only the start.
    result: String,
}

struct Bench {
    lang: Arc<Lang>,
    palette: Palette,
    chains: Vec<TextChain>,
    /// Of the clip that was selected. None if it has no text.
    text: Option<String>,
    code: bool,
    steps: Vec<Transform>,
    typed: String,
    /// The id of the tool that is picked, or empty.
    picked: String,
    /// None while there is nothing that can be used.
    shown: Option<Shown>,
    /// How often a result was asked for.
    asked: usize,
    tools: Rc<VecModel<ToolRow>>,
    /// The result takes longer than until the next key.
    slow: bool,
    pasted: Vec<String>,
    saved: Vec<String>,
}

impl Bench {
    fn new(text: Option<&str>, chains: Vec<TextChain>, lang: impl Into<Arc<Lang>>) -> Bench {
        let lang = lang.into();
        let applies = |id: &str| match id.strip_prefix("text-").and_then(tool) {
            Some(_) => Applies::Yes,
            None => Applies::No,
        };
        Bench {
            palette: Palette::new(&lang, &Keymap::default(), |_| None, applies),
            lang,
            chains,
            text: text.map(String::from),
            code: false,
            steps: Vec::new(),
            typed: String::new(),
            picked: String::new(),
            shown: None,
            asked: 0,
            tools: Rc::default(),
            slow: false,
            pasted: Vec::new(),
            saved: Vec::new(),
        }
    }

    /// The own tool that is picked.
    fn own(&self) -> Option<&TextChain> {
        let ids = own_ids(&self.chains);
        Some(&self.chains[ids.iter().position(|id| *id == self.picked)?])
    }

    /// The steps that are done and those of the picked tool. A chain from the settings file may name
    /// a tool that does not exist, and then that name is the error.
    fn all(&self) -> Result<Vec<Transform>, String> {
        let mut all = self.steps.clone();
        match self.own() {
            Some(chain) => {
                for step in &chain.steps {
                    all.push(tool(step).ok_or_else(|| step.clone())?);
                }
            }
            None => all.extend(tool(&self.picked)),
        }
        Ok(all)
    }

    fn label(&self, tool: Transform) -> &str {
        self.lang.label(entry(tool))
    }

    fn own_row(
        &self,
        id: &str,
        chain: &TextChain,
        marks: &[Range<usize>],
        section: &str,
    ) -> ToolRow {
        let steps = chain.steps.iter().map(|step| match tool(step) {
            Some(tool) => self.label(tool),
            None => step,
        });
        let steps: Vec<&str> = steps.collect();
        ToolRow {
            id: id.into(),
            help: Help {
                label: chain.name.as_str().into(),
                description: steps.join(", ").into(),
                cost: "".into(),
            },
            parts: ModelRc::new(VecModel::from(pieces(&chain.name, marks))),
            section: section.into(),
            own: true,
        }
    }

    fn row(&self, tool: Transform, marks: &[Range<usize>], section: &str) -> ToolRow {
        let entry = entry(tool);
        let label = self.lang.label(entry);
        ToolRow {
            id: tool.id().into(),
            help: Help {
                label: label.into(),
                description: self.lang.text(entry).into(),
                cost: "".into(),
            },
            parts: ModelRc::new(VecModel::from(pieces(label, marks))),
            section: section.into(),
            own: false,
        }
    }

    fn rows(&self) -> Vec<ToolRow> {
        let typed = self.typed.trim();
        let ids = own_ids(&self.chains);
        let chains = ids.iter().zip(&self.chains);
        if typed.is_empty() {
            let own = chains.enumerate().map(|(at, (id, chain))| {
                let section = if at == 0 { "own" } else { "" };
                (section, self.own_row(id, chain, &[], ""))
            });
            let sections = SECTIONS.iter().flat_map(|(section, ids)| {
                ids.iter().enumerate().map(|(at, id)| {
                    let section = if at == 0 { *section } else { "" };
                    (section, self.row(tool(id).unwrap(), &[], ""))
                })
            });
            let rows = own.chain(sections).map(|(section, mut row)| {
                if !section.is_empty() {
                    row.section = say(&self.lang, section);
                }
                row
            });
            return rows.collect();
        }
        // shortcut: finds an own tool only by the letters as they are, use `fold` of palette.rs.
        let wanted = typed.to_lowercase();
        let own = chains.filter_map(|(id, chain)| {
            let at = chain.name.to_lowercase().find(&wanted)?;
            let from = chain.name.get(..at)?.chars().count();
            let mark = from..from + typed.chars().count();
            Some(self.own_row(id, chain, &[mark], ""))
        });
        let hits = self.palette.list(typed, &[]).into_iter();
        let hits = hits.filter_map(|hit| {
            let tool = tool(hit.row.entry.id.strip_prefix("text-")?)?;
            Some(self.row(tool, &hit.marks, ""))
        });
        own.chain(hits).collect()
    }

    fn side(&self, label: &str, text: &str, code: bool, same: bool) -> ToolText {
        let lang = &self.lang;
        let end = text.char_indices().nth(SHOWN).map(|(at, _)| at);
        let count =
            |key: &str, count: usize| lang.count(&format!("text-tools.{key}"), count as u64, &[]);
        let mut note = format!(
            "{}, {}",
            count("lines", text.lines().count()),
            count("characters", text.chars().count())
        );
        if same {
            note = say(lang, "same").to_string();
        }
        if end.is_some() {
            note = format!("{note}, {}", say(lang, "start"));
        }
        ToolText {
            label: say(lang, label),
            note: note.into(),
            text: text[..end.unwrap_or(text.len())].into(),
            code,
            rtl: is_rtl(text),
        }
    }

    /// The text of the clip, or that it has none.
    fn show_original(&self, screen: &TextTools) {
        match &self.text {
            Some(text) => screen.set_original(self.side("original", text, self.code, false)),
            None => screen.set_empty(say(&self.lang, "empty")),
        }
    }

    fn search(&mut self, screen: &TextTools, typed: &str) {
        self.typed = typed.into();
        self.tools.set_vec(self.rows());
        let at = self.tools.iter().position(|row| row.id == *self.picked);
        screen.set_current(at.map_or(-1, |at| at as i32));
    }

    /// Takes the settings as they are now, whoever changed them.
    fn take_chains(&mut self, screen: &TextTools, chains: Vec<TextChain>) {
        self.chains = chains;
        let typed = self.typed.clone();
        self.search(screen, &typed);
        if screen.get_current() < 0 {
            self.picked.clear();
        }
        self.show(screen);
    }

    fn show(&mut self, screen: &TextTools) {
        self.asked += 1;
        let before = self.shown.take();
        let lang = &self.lang;
        let Some(text) = &self.text else {
            screen.set_ready(false);
            return;
        };
        let (all, unknown) = match self.all() {
            Ok(all) => (all, None),
            Err(step) => (self.steps.clone(), Some(step)),
        };
        // Which part of the line each step is, to mark the one that failed.
        let (mut line, mut places) = (String::new(), Vec::new());
        for (at, tool) in all.iter().enumerate() {
            if at > 0 {
                line.push_str("   ");
            }
            let from = line.len();
            line.push_str(&format!("{}\u{a0}{}", at + 1, self.label(*tool)));
            places.push(from..line.len());
        }
        let several = all.len() > 1 || !self.steps.is_empty() || self.own().is_some();
        let line = if several { line } else { String::new() };
        screen.set_line(line.as_str().into());
        screen.set_steps(self.steps.len() as i32);
        let kept = self.chains.iter().any(|chain| {
            let ids = all.iter().map(|tool| tool.id());
            ids.eq(chain.steps.iter().map(String::as_str))
        });
        let (mut result, mut failure, mut failed) = (ToolText::default(), String::new(), 0..0);
        let mut shown = None;
        if let Some(step) = &unknown {
            result.label = say(lang, "result");
            let reason = lang.say("text-tools.error.unknown", &[("step", step)]);
            failure = format!("{reason} {}", say(lang, "unchanged"));
        } else if !all.is_empty() {
            // A step that was added has its result already.
            let made = match before {
                Some(before) if before.steps == all && before.text == *text => Ok(before.result),
                _ => chain(text, &all),
            };
            match made {
                Ok(made) => {
                    let json = [Transform::PrettyJson, Transform::MinifyJson];
                    let code = self.code || all.last().is_some_and(|tool| json.contains(tool));
                    result = self.side("result", &made, code, made == *text);
                    shown = Some(Shown {
                        text: text.clone(),
                        steps: all.clone(),
                        result: made,
                    });
                }
                Err(error) => {
                    result.label = say(lang, "result");
                    failure = why(lang, &error.error);
                    if all.len() > 1 {
                        let number = (error.step + 1).to_string();
                        let values = [
                            ("number", &*number),
                            ("tool", self.label(error.tool)),
                            ("reason", &*failure),
                        ];
                        failure = lang.say("text-tools.step", &values);
                        failed = places[error.step].clone();
                    }
                    failure = format!("{failure} {}", say(lang, "unchanged"));
                }
            }
        }
        screen.set_nameable(all.len() > 1 && !kept && failure.is_empty());
        screen.set_failed_from(failed.start as i32);
        screen.set_failed_to(failed.end as i32);
        screen.set_failed_line(line[..failed.end].into());
        screen.set_result(result);
        screen.set_failure(failure.into());
        screen.set_ready(true);
        self.shown = shown;
    }
}

/// `after` comes after every callback that pastes, saves or changes the own tools, when the bench is
/// free again.
fn connect(frame: &Frame, bench: &Rc<RefCell<Bench>>, after: Rc<dyn Fn()>) {
    let screen = frame.global::<TextTools>();
    {
        let bench = bench.borrow();
        let lang = &bench.lang;
        let button = |key: &str| Help {
            label: say(lang, key),
            description: say(lang, &format!("{key}-help")),
            cost: "".into(),
        };
        screen.set_title(lang.area(help::Area::TextTools).into());
        screen.set_nothing(say(lang, "nothing"));
        screen.set_hint(say(lang, "hint"));
        screen.set_refusal(say(lang, "name-taken"));
        screen.set_name_hint(say(lang, "name-hint"));
        screen.set_line_label(say(lang, "steps"));
        screen.set_name(Help {
            label: say(lang, "name"),
            ..Default::default()
        });
        screen.set_add(button("add"));
        screen.set_back(button("back"));
        screen.set_remove(button("remove"));
        screen.set_save(button("save"));
        screen.set_paste(button("paste"));
        screen.set_tools(bench.tools.clone().into());
    }

    macro_rules! on {
        ($set:ident, |$bench:ident, $screen:ident $(, $arg:ident)*| $body:expr) => {{
            let (bench, frame, after) = (bench.clone(), frame.as_weak(), after.clone());
            screen.$set(move |$($arg),*| {
                let frame = frame.unwrap();
                let $screen = frame.global::<TextTools>();
                let done = {
                    let $bench = &mut *bench.borrow_mut();
                    $body
                };
                after();
                done
            });
        }};
    }
    on!(on_search, |bench, screen, typed| bench
        .search(&screen, &typed));
    on!(on_picked, |bench, screen, id| {
        bench.picked = id.to_string();
        if bench.slow {
            bench.asked += 1;
            bench.shown = None;
            screen.set_ready(false);
            return;
        }
        bench.show(&screen);
    });
    on!(on_step_added, |bench, screen| {
        if let Some(shown) = &bench.shown {
            bench.steps = shown.steps.clone();
            bench.picked.clear();
            bench.show(&screen);
        }
    });
    on!(on_step_taken_back, |bench, screen| {
        bench.steps.pop();
        bench.picked.clear();
        bench.show(&screen);
    });
    on!(on_pasted, |bench, _screen| {
        let shown = bench.shown.iter();
        bench.pasted.extend(shown.map(|shown| shown.result.clone()));
    });
    on!(on_saved, |bench, _screen| {
        let shown = bench.shown.iter();
        bench.saved.extend(shown.map(|shown| shown.result.clone()));
    });
    on!(on_named, |bench, screen, name| {
        let name = name.trim();
        let same = |chain: &TextChain| chain.name.to_lowercase() == name.to_lowercase();
        if bench.chains.iter().any(same) {
            return false;
        }
        if let Some(shown) = bench.shown.as_ref().filter(|_| !name.is_empty()) {
            let steps = shown.steps.iter().map(|tool| tool.id().into());
            let mut chains = bench.chains.clone();
            chains.push(TextChain {
                name: name.into(),
                steps: steps.collect(),
            });
            bench.take_chains(&screen, chains);
        }
        true
    });
    on!(on_removed, |bench, screen, id| {
        let mut chains = bench.chains.clone();
        let mut ids = own_ids(&chains).into_iter();
        chains.retain(|_| ids.next().is_none_or(|own| *id != *own));
        bench.picked.clear();
        bench.take_chains(&screen, chains);
    });
}
