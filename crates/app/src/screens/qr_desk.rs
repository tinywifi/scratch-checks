// The code in `qr.slint`. `qr.rs` includes it for the app, and `tests/qr_screen.rs` for its own window, so it
// has no imports. `QrWindow` is the window with the global.

fn connect(window: &QrWindow, text: String, lang: Arc<Lang>) {
    let screen = window.global::<Qr>();
    let description = entry("qr-code").map(|entry| lang.text(entry).into());
    screen.set_help(Help {
        label: lang.say("qr.code", &[]).into(),
        description: description.unwrap_or_default(),
        cost: SharedString::default(),
    });
    screen.set_hint(lang.say("qr.hint", &[]).into());
    screen.set_too_small(lang.say("qr.too-small", &[]).into());
    let start: String = text.chars().take(1000).collect();
    screen.set_text(start.into());
    let window = window.as_weak();
    screen.on_resized(move |room| {
        let Some(window) = window.upgrade() else {
            return;
        };
        let screen = window.global::<Qr>();
        match qr_picture(&text, u32::try_from(room).unwrap_or(0), &lang) {
            Ok(Picture { side, pixels }) => {
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, side, side);
                screen.set_code(Image::from_rgba8(pixels));
                screen.set_sentence("".into());
            }
            Err(sentence) => screen.set_sentence(sentence.into()),
        }
    });
}
