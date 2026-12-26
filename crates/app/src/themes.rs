use crate::lang::Lang;
use crate::settings::{Look, Settings};
use crate::{FileColours, LookName, MainWindow};
use slint::{Color, ComponentHandle};
use std::io::{self, Read};
use toml_edit::{Document, Item};

const VERSION: i64 = 1;
const MOST_BYTES: u64 = 16 * 1024;
const TEXT_CONTRAST: f64 = 4.5;
// WCAG asks this of a colour that alone shows a state, here which row is selected.
const STATE_CONTRAST: f64 = 3.0;

const NAMES: &str =
    "surface, text, quiet, line, mark, hover, marked, found, found-on-marked, accent and on-accent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Light,
    Dark,
}

/// The colours of `ui/theme.slint`, under the same names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub base: Base,
    pub surface: Colour,
    pub text: Colour,
    pub quiet: Colour,
    pub line: Colour,
    pub mark: Colour,
    pub hover: Colour,
    pub marked: Colour,
    pub found: Colour,
    pub found_on_marked: Colour,
    pub accent: Colour,
    pub on_accent: Colour,
}

const fn solid(rgb: u32) -> Colour {
    let [_, red, green, blue] = rgb.to_be_bytes();
    Colour {
        red,
        green,
        blue,
        alpha: 255,
    }
}

/// Version 1 defaults are frozen. Partial files must keep their original colours.
pub const fn built_in(base: Base) -> Theme {
    match base {
        Base::Light => Theme {
            base,
            surface: solid(0xf6f5f2),
            text: solid(0x1f1e1c),
            quiet: solid(0x6b6862),
            line: solid(0xe0dcd4),
            mark: solid(0x8f8b82),
            hover: solid(0xeceae4),
            marked: solid(0xecd8cb),
            found: solid(0xebb088),
            found_on_marked: solid(0xdd9a6c),
            accent: solid(0xa84813),
            on_accent: solid(0xffffff),
        },
        Base::Dark => Theme {
            base,
            surface: solid(0x1c1c1a),
            text: solid(0xe9e7e1),
            quiet: solid(0x98948b),
            line: solid(0x34332f),
            mark: solid(0x6b6962),
            hover: solid(0x262624),
            marked: solid(0x543b29),
            found: solid(0x543b29),
            found_on_marked: solid(0x825a3b),
            accent: solid(0xe58a4e),
            on_accent: solid(0x1c1c1a),
        },
    }
}

impl Theme {
    fn slot(&mut self, name: &str) -> Option<&mut Colour> {
        Some(match name {
            "surface" => &mut self.surface,
            "text" => &mut self.text,
            "quiet" => &mut self.quiet,
            "line" => &mut self.line,
            "mark" => &mut self.mark,
            "hover" => &mut self.hover,
            "marked" => &mut self.marked,
            "found" => &mut self.found,
            "found-on-marked" => &mut self.found_on_marked,
            "accent" => &mut self.accent,
            "on-accent" => &mut self.on_accent,
            _ => return None,
        })
    }
}

// What stands in the file is never repeated: the setting may name a wrong file, with secrets in it.
pub fn parse(text: &str) -> Result<Theme, String> {
    let line = |at: usize| 1 + text.bytes().take(at).filter(|&b| b == b'\n').count();
    let file = Document::parse(text).map_err(|error| {
        let at = line(error.span().map_or(0, |span| span.start));
        format!("Line {at} of the theme file is not valid TOML; correct that line.")
    })?;
    let table = file.as_table();
    let line_of = |name: &str| {
        let span = table
            .get_key_value(name)
            .and_then(|(key, item)| key.span().or_else(|| item.span()));
        line(span.map_or(0, |span| span.start))
    };

    // Before anything else, because a later version may have names that this one does not know.
    match table.get("version").map(Item::as_integer) {
        Some(Some(VERSION)) => {}
        Some(Some(later)) if later > VERSION => {
            return Err("The theme file was made for a later version of Hoardling; \
                        update Hoardling or use an older theme."
                .into());
        }
        Some(_) => {
            let at = line_of("version");
            return Err(format!(
                "Line {at} of the theme file must read version = 1."
            ));
        }
        None => return Err("The theme file needs the line version = 1.".into()),
    }
    let base = match table.get("based-on").map(Item::as_str) {
        Some(Some("light")) => Base::Light,
        Some(Some("dark")) => Base::Dark,
        Some(_) => {
            let at = line_of("based-on");
            return Err(format!(
                "Line {at} of the theme file must say \"light\" or \"dark\" after based-on."
            ));
        }
        None => {
            return Err("The theme file needs the line based-on = \"light\" or \
                        based-on = \"dark\"."
                .into());
        }
    };

    let mut theme = built_in(base);
    for (name, item) in table.iter() {
        if name == "version" || name == "based-on" {
            continue;
        }
        let Some(slot) = theme.slot(name) else {
            let at = line_of(name);
            return Err(format!(
                "Line {at} of the theme file has a name that is not a colour; \
                 the colours are {NAMES}."
            ));
        };
        let Some(colour) = item.as_str().and_then(colour) else {
            let at = line_of(name);
            return Err(format!(
                "Line {at} of the theme file needs a colour written as \
                 \"#rrggbb\" or \"#rrggbbaa\"."
            ));
        };
        *slot = colour;
    }
    if theme.surface.alpha != 255 {
        let at = line_of("surface");
        return Err(format!(
            "The surface colour on line {at} of the theme file is half-transparent; \
             write it as \"#rrggbb\"."
        ));
    }
    check(&theme)?;
    Ok(theme)
}

fn colour(text: &str) -> Option<Colour> {
    let hex = text.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let rgba = if hex.len() == 6 {
        value << 8 | 0xff
    } else {
        value
    };
    let [red, green, blue, alpha] = rgba.to_be_bytes();
    Some(Colour {
        red,
        green,
        blue,
        alpha,
    })
}

// Every text and background that meet in the .slint files, and the selected row in the list.
fn check(theme: &Theme) -> Result<(), String> {
    let pairs = [
        (TEXT_CONTRAST, "text", theme.text, "surface", theme.surface),
        (TEXT_CONTRAST, "text", theme.text, "hover", theme.hover),
        (TEXT_CONTRAST, "text", theme.text, "marked", theme.marked),
        (TEXT_CONTRAST, "text", theme.text, "found", theme.found),
        (
            TEXT_CONTRAST,
            "text",
            theme.text,
            "found-on-marked",
            theme.found_on_marked,
        ),
        (
            TEXT_CONTRAST,
            "quiet",
            theme.quiet,
            "surface",
            theme.surface,
        ),
        (TEXT_CONTRAST, "quiet", theme.quiet, "hover", theme.hover),
        (
            TEXT_CONTRAST,
            "on-accent",
            theme.on_accent,
            "accent",
            theme.accent,
        ),
        (
            STATE_CONTRAST,
            "accent",
            theme.accent,
            "surface",
            theme.surface,
        ),
    ];
    let surface = [theme.surface.red, theme.surface.green, theme.surface.blue].map(f64::from);
    for (least, ink_name, ink, back_name, back) in pairs {
        let back = over(back, surface);
        let ratio = contrast(ink, back);
        if ratio < least {
            // Rounded down, so that 4.497 is not shown as 4.5.
            let shown = (ratio * 10.0).floor() / 10.0;
            return Err(format!(
                "In the theme file, {ink_name} on {back_name} has a contrast of {shown:.1} to 1 \
                 and needs at least {least:.1} to 1; change one of the two colours."
            ));
        }
    }
    Ok(())
}

fn contrast(ink: Colour, back: [f64; 3]) -> f64 {
    let (a, b) = (luminance(over(ink, back)), luminance(back));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn over(colour: Colour, under: [f64; 3]) -> [f64; 3] {
    let alpha = f64::from(colour.alpha) / 255.0;
    let top = [colour.red, colour.green, colour.blue].map(f64::from);
    std::array::from_fn(|i| (top[i] * alpha + under[i] * (1.0 - alpha)).round())
}

// Relative luminance as WCAG defines it.
fn luminance(rgb: [f64; 3]) -> f64 {
    let [r, g, b] = rgb.map(|part| {
        let part = part / 255.0;
        if part <= 0.04045 {
            part / 12.92
        } else {
            ((part + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// `read` returns the start of the file, at most as many bytes as it is asked for.
pub fn load(read: impl FnOnce(u64) -> io::Result<Vec<u8>>) -> Result<Theme, String> {
    let bytes = read(MOST_BYTES + 1).map_err(
        |_| "The theme file could not be read; check that it is there and that you may open it.",
    )?;
    if bytes.len() as u64 > MOST_BYTES {
        return Err("The theme file is larger than 16 KiB; name a theme file instead.".into());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "The theme file is not UTF-8 text; save it as UTF-8.")?;
    parse(&text)
}

impl From<Colour> for Color {
    fn from(c: Colour) -> Self {
        Color::from_argb_u8(c.alpha, c.red, c.green, c.blue)
    }
}

impl Theme {
    fn colours(self, danger: Color) -> FileColours {
        let surface = [self.surface.red, self.surface.green, self.surface.blue].map(f64::from);
        let opaque = |c| {
            let [r, g, b] = over(c, surface).map(|v| v as u8);
            Color::from_rgb_u8(r, g, b)
        };
        let grounds = [
            surface,
            over(self.hover, surface),
            over(self.marked, surface),
        ];
        let edge = |c: &Colour| grounds.iter().all(|&g| contrast(*c, g) >= STATE_CONTRAST);
        let control = [self.line, self.mark]
            .into_iter()
            .find(edge)
            .unwrap_or(self.text);
        let quiet = if contrast(self.quiet, grounds[2]) >= TEXT_CONTRAST {
            self.quiet
        } else {
            self.text
        };
        let warning = solid(danger.as_argb_encoded());
        FileColours {
            active: true,
            dark: self.base == Base::Dark,
            surface: self.surface.into(),
            text: self.text.into(),
            quiet: quiet.into(),
            line: self.line.into(),
            mark: self.mark.into(),
            control_line: control.into(),
            focus: if edge(&self.accent) {
                self.accent
            } else {
                self.text
            }
            .into(),
            danger: if grounds[..2]
                .iter()
                .all(|&g| contrast(warning, g) >= TEXT_CONTRAST)
            {
                danger
            } else {
                self.text.into()
            },
            hover: opaque(self.hover),
            marked: opaque(self.marked),
            found: opaque(self.found),
            found_on_marked: opaque(self.found_on_marked),
            accent: opaque(self.accent),
            on_accent: self.on_accent.into(),
        }
    }
}

// The anonymous Slint struct has its fields in alphabetical order: edge, fine, ink, swap.
fn resolve_dye(fill: Color, dark: bool, grounds: [Color; 5]) -> (Color, Color, Color, bool) {
    let rgb = |c: Color| [c.red(), c.green(), c.blue()].map(f64::from);
    let y = |c| luminance(rgb(c)) + 0.05;
    let ratio = |a: f64, b: f64| a.max(b) / a.min(b);
    let ink = |v: f64| {
        if v * v >= 0.05 * 1.05 {
            Color::from_rgb_u8(0, 0, 0)
        } else {
            Color::from_rgb_u8(255, 255, 255)
        }
    };
    let setup = if dark {
        [0x20262e, 0x161c24]
    } else {
        [0xffffff, 0xedf2f7]
    };
    let mut limiting = if dark { 0. } else { 1.05 };
    let mut edge = fill;
    let value = y(fill);
    for ground in grounds
        .into_iter()
        .chain(setup.map(|c| Color::from(solid(c))))
    {
        let back = y(ground);
        limiting = if dark {
            back.max(limiting)
        } else {
            back.min(limiting)
        };
        if ratio(value, back) < STATE_CONTRAST {
            edge = ink(back);
        }
    }
    let mut fine = fill;
    if ratio(value, limiting) < TEXT_CONTRAST {
        // At fixed HSL hue and saturation each channel's distance from lightness
        // scales with min(L, 1-L). Work in byte units until rounding.
        let [r, g, b] = rgb(fill);
        let light = (r.min(g).min(b) + r.max(g).max(b)) / 2.;
        let span = |l: f64| l.min(255. - l);
        let slope = rgb(fill).map(|v| {
            if span(light) == 0. {
                0.
            } else {
                (v - light) / span(light)
            }
        });
        fine = ink(limiting);
        let mut good = f64::from(fine.red());
        let mut bad = light;
        for _ in 0..12 {
            let mid = (good + bad) / 2.;
            let [r, g, b] = slope.map(|s| (mid + s * span(mid)).round_ties_even() as u8);
            let candidate = Color::from_rgb_u8(r, g, b);
            if ratio(y(candidate), limiting) >= TEXT_CONTRAST {
                good = mid;
                fine = candidate;
            } else {
                bad = mid;
            }
        }
    }
    let swap = ratio(value, y(Color::from_rgb_u8(255, 211, 105))) < STATE_CONTRAST;
    (edge, fine, ink(value), swap)
}

fn network_path(path: &str) -> bool {
    if let Some(local) = path.strip_prefix(r"\\?\")
        && matches!(
            local.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]
        )
    {
        return false;
    }
    matches!(path.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..])
}

/// Gives the sentence about a colour file that is not used although one is named.
pub fn apply(window: &MainWindow, settings: &Settings, lang: &Lang) -> Option<String> {
    let t = window.global::<crate::Theme>();
    t.set_look(look_name(settings.look));
    let system = hoardling_sys::contrast::read();
    t.on_resolve_dye(|fill, dark, sheet, list, hover, marked, key| {
        resolve_dye(fill, dark, [sheet, list, hover, marked, key])
    });
    t.set_dye(
        settings
            .accent
            .rgb(system.accent)
            .map(|[r, g, b]| Color::from_rgb_u8(r, g, b))
            .unwrap_or_default(),
    );
    t.set_scale(system.text_scale);
    t.set_hc(system.high);
    t.set_file(FileColours::default());
    if system.high {
        if let Some(c) = system.colours {
            let rgb = |[r, g, b]: [u8; 3]| Color::from_rgb_u8(r, g, b);
            t.set_window_ground(rgb(c.window));
            t.set_window_ink(rgb(c.window_text));
            t.set_highlight(rgb(c.highlight));
            t.set_highlight_ink(rgb(c.highlight_text));
            t.set_ring(rgb(c.window_text));
        }
        return None;
    }
    let path = settings.theme_file.as_deref().filter(|p| !p.is_empty())?;
    if network_path(path) {
        return Some(lang.say("settings.network-theme", &[]));
    }
    match load(|limit| {
        // Opening a pipe would wait for somebody to write into it.
        if !std::fs::metadata(path)?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(limit)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }) {
        Ok(theme) => {
            // The file's base determines the danger ink even if the system is in the other mode.
            t.set_file(FileColours {
                active: true,
                dark: theme.base == Base::Dark,
                ..Default::default()
            });
            t.set_file(theme.colours(t.get_native_danger()));
            None
        }
        Err(why) => Some(lang.english(&why).into_owned()),
    }
}

/// What tells that the colour file is another one than before. `None` if there is none to read.
pub(crate) fn stamp(path: &str) -> Option<(std::time::SystemTime, u64)> {
    if path.is_empty() || network_path(path) {
        return None;
    }
    let file = std::fs::metadata(path).ok()?;
    Some((file.modified().ok()?, file.len()))
}

pub(crate) fn look_name(look: Look) -> LookName {
    match look {
        Look::Sheet => LookName::Sheet,
        Look::Menu => LookName::Menu,
        Look::Workbench => LookName::Workbench,
        Look::Glide => LookName::Glide,
        Look::Still => LookName::Still,
        Look::Inset => LookName::Inset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHT: &str = "version = 1\nbased-on = \"light\"\n";
    const DARK: &str = "version = 1\nbased-on = \"dark\"\n";

    fn refusal(text: &str) -> String {
        parse(text).unwrap_err()
    }

    #[test]
    fn built_in_themes_pass_the_check() {
        for base in [Base::Light, Base::Dark] {
            assert_eq!(check(&built_in(base)), Ok(()), "{base:?}");
        }
    }

    #[test]
    fn what_is_not_set_comes_from_the_base() {
        assert_eq!(parse(LIGHT), Ok(built_in(Base::Light)));
        let theme = parse(&format!(
            "{DARK}on-accent = \"#000000\"\nline = \"#12345678\"\n"
        ));
        let expect = Theme {
            on_accent: solid(0),
            line: Colour {
                alpha: 0x78,
                ..solid(0x123456)
            },
            ..built_in(Base::Dark)
        };
        assert_eq!(theme, Ok(expect));
    }

    #[test]
    fn low_contrast_is_refused() {
        for (set, text, back) in [
            ("text = \"#bbbbbb\"", "text", "surface"),
            ("hover = \"#777777\"", "text", "hover"),
            ("marked = \"#777777\"", "text", "marked"),
            ("found = \"#777777\"", "text", "found"),
            ("found-on-marked = \"#777777\"", "text", "found-on-marked"),
            ("quiet = \"#999999\"", "quiet", "surface"),
            ("hover = \"#d8d8d8\"", "quiet", "hover"),
            (
                "on-accent = \"#000000\"\naccent = \"#333333\"",
                "on-accent",
                "accent",
            ),
            (
                "on-accent = \"#1f1e1c\"\naccent = \"#f6f5f2\"",
                "accent",
                "surface",
            ),
        ] {
            let said = refusal(&format!("{LIGHT}{set}\n"));
            let pair = format!("{text} on {back} has a contrast of ");
            assert!(said.contains(&pair), "{set}: {said}");
        }
    }

    #[test]
    fn text_needs_four_and_a_half_to_one() {
        let backgrounds = ["surface", "hover", "marked", "found", "found-on-marked"];
        let white = backgrounds.map(|name| format!("{name} = \"#ffffff\"\n"));
        let white = format!("{LIGHT}{}", white.concat());
        parse(&format!("{white}text = \"#767676\"\n")).unwrap();
        let said = refusal(&format!("{white}text = \"#777777\"\n"));
        assert!(
            said.contains("text on surface") && said.contains("4.4 to 1"),
            "{said}"
        );
    }

    #[test]
    fn a_half_transparent_colour_is_judged_on_its_background() {
        // Black at half strength looks grey on white, and hardly shows on black.
        let said = refusal(&format!("{LIGHT}text = \"#00000060\"\n"));
        assert!(said.contains("text on surface"), "{said}");
        // A background that is mostly clear looks like the surface under it.
        parse(&format!("{LIGHT}hover = \"#00000008\"\n")).unwrap();
        let said = refusal(&format!("{DARK}accent = \"#e58a4e20\"\n"));
        assert!(said.contains("on-accent on accent"), "{said}");
        // On the surface this white would pass.
        let said = refusal(&format!(
            "{LIGHT}accent = \"#903000\"\non-accent = \"#ffffff80\"\n"
        ));
        assert!(said.contains("on-accent on accent"), "{said}");
        let said = refusal(&format!("{LIGHT}surface = \"#ffffff80\"\n"));
        assert!(
            said.contains("surface") && said.contains("line 3"),
            "{said}"
        );
    }

    #[test]
    fn what_cannot_be_read_is_told_with_its_line() {
        for (text, part) in [
            (format!("{LIGHT}txet = \"#000000\"\n"), "line 3"),
            (format!("{LIGHT}[more]\n"), "line 3"),
            (format!("{LIGHT}text = \"black\"\n"), "line 3"),
            (format!("{LIGHT}text = \"#12345\"\n"), "line 3"),
            (format!("{LIGHT}text = \"#+12345\"\n"), "line 3"),
            (format!("{LIGHT}text = \"#é1234\"\n"), "line 3"),
            (format!("{LIGHT}text = 5\n"), "line 3"),
            (format!("{LIGHT}text = \n"), "line 3"),
            ("version = 1\nbased-on = \"grey\"\n".into(), "line 2"),
            ("version = 1\n".into(), "based-on"),
            ("based-on = \"light\"\n".into(), "version = 1"),
            ("version = \"1\"\nbased-on = \"light\"\n".into(), "line 1"),
            ("version = 2\nshiny = true\n".into(), "later version"),
        ] {
            let said = refusal(&text);
            assert!(said.to_lowercase().contains(part), "{text:?}: {said}");
        }
    }

    #[test]
    fn what_stands_in_the_file_is_not_repeated() {
        for line in [
            "hunter2 = 1",
            "text = \"hunter2\"",
            "text = hunter2",
            "a = \"hunter2",
        ] {
            let said = refusal(&format!("{LIGHT}{line}\n"));
            assert!(!said.contains("hunter2"), "{said}");
        }
    }

    #[test]
    fn network_paths_are_recognised_without_opening_the_file() {
        for path in [
            r"\\server\share\theme",
            "//server/share/theme",
            r"\\?\UNC\server\share\theme",
            r"\/server/share",
        ] {
            assert!(network_path(path));
        }
        for path in [
            "theme.toml",
            "/home/user/theme",
            r"C:\theme",
            r"\\?\C:\theme",
        ] {
            assert!(!network_path(path));
        }
    }

    #[test]
    fn a_file_is_read_up_to_a_limit() {
        let file = |bytes: Vec<u8>| {
            load(move |limit| Ok(bytes.into_iter().take(limit as usize).collect()))
        };
        assert_eq!(file(LIGHT.into()), Ok(built_in(Base::Light)));
        // Notepad may put a mark in front.
        let marked = format!("\u{feff}{LIGHT}");
        assert_eq!(file(marked.into()), Ok(built_in(Base::Light)));
        let long = format!("{LIGHT}#{}\n", "x".repeat(20_000));
        assert!(file(long.into()).unwrap_err().contains("larger than"));
        assert!(file(vec![0xff]).unwrap_err().contains("UTF-8"));
        let gone = load(|_| Err(io::ErrorKind::NotFound.into()));
        assert!(gone.unwrap_err().contains("could not be read"));
    }

    #[test]
    fn the_example_in_the_manual_loads() {
        let manual = include_str!("../../../docs/themes.md").replace("\r\n", "\n");
        let (_, rest) = manual.split_once("```toml\n").unwrap();
        let (example, _) = rest.split_once("```").unwrap();
        let theme = parse(example).unwrap();
        assert_ne!(theme, built_in(theme.base));
        for name in NAMES.replace(" and", ",").split(", ") {
            assert!(example.contains(&format!("\n{name} = ")), "{name}");
        }
    }
}
