// What `compare.slint` shows of a comparison. `compare.rs` includes it for the app, and
// `tests/compare_screen.rs` for its own window, so it has no imports.

fn control(lang: &Lang, key: &str) -> Help {
    Help {
        label: lang.say(key, &[]).into(),
        description: lang.say(&format!("{key}-text"), &[]).into(),
        cost: SharedString::default(),
    }
}

/// What is the same for every two clips.
fn set_words(screen: &Compare, lang: Arc<Lang>) {
    screen.set_lines(control(&lang, "compare.lines"));
    screen.set_previous(control(&lang, "compare.previous"));
    screen.set_next(control(&lang, "compare.next"));
    screen.on_place(move |present, count| {
        let [number, count] = [present + 1, count].map(|n| lang.number(n.max(0) as u64));
        let values = [("number", &*number), ("count", &*count)];
        lang.say("compare.place", &values).into()
    });
}

fn fill(screen: &Compare, found: Comparison, lang: &Arc<Lang>) {
    let rows = match found {
        Comparison::NoRows(why) => return screen.set_sentence(why.sentence(lang).into()),
        Comparison::Rows(rows) => ChangeRows::new(rows, lang.clone()),
    };
    screen.set_sentence("".into());
    screen.set_note(rows.note().unwrap_or_default().into());
    screen.set_changes(ModelRc::new(VecModel::from(rows.firsts().to_vec())));
    screen.set_present(0);
    screen.set_rows(ModelRc::new(rows));
}
