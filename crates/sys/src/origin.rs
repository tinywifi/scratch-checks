// Where a copy came from, as far as both systems share it. They are the only
// callers, and neither exists elsewhere.
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

use std::net::Ipv6Addr;

use hoardling_core::{App, Seen, Source};

const MAX_TITLE: usize = 500;
const MAX_ADDRESS: usize = 2_000;
const MAX_INPUT: usize = 64 << 10;

/// The app in front at the time of a copy.
#[derive(Clone)]
pub(crate) enum Front {
    /// With the title of its window.
    Other(App, Seen),
    /// Hoardling itself. That says nothing about who made the copy.
    Own(App),
    Unknown,
}

/// What the owner of the clipboard cannot tell is taken from the app in front:
/// the title alone when the owner is known, its names too when it is not. An
/// owner whose names the system keeps to itself has empty ones and stays without.
pub(crate) fn settle(owner: Option<(App, Seen)>, front: Front, title_wanted: bool) -> Source {
    let (app, title, guessed) = match (owner, &front) {
        (Some((app, Seen::Missing)), Front::Other(_, title)) => {
            let guessed = matches!(title, Seen::Text(_) | Seen::Unreadable);
            (app, title.clone(), guessed)
        }
        (Some((app, title)), _) => (app, title, false),
        (None, Front::Other(app, title)) => (app.clone(), title.clone(), true),
        (None, _) if title_wanted => (App::default(), Seen::Unreadable, false),
        (None, _) => (App::default(), Seen::Missing, false),
    };
    let front = match front {
        Front::Other(front, _) => front,
        // The rules take a copy that has no app at all for one that nobody knows.
        Front::Own(ours) if app != App::default() => ours,
        Front::Own(_) | Front::Unknown => App::default(),
    };
    Source {
        program: app.program,
        path: app.path,
        front,
        window_title: title,
        page_address: Seen::Missing,
        guessed,
        remote: false,
        private: false,
    }
}

/// Whether two copies can come from the same program. One whose program cannot be named can come
/// from any.
pub fn may_be_same_program(a: &Source, b: &Source) -> bool {
    // The app in front stands in for an owner that is not known. macOS never knows one, so it has
    // to do there, but only next to another that was found the same way.
    let is_stand_in = |source: &Source| {
        let front = &source.front;
        source.guessed && (&source.program, &source.path) == (&front.program, &front.path)
    };
    let both = is_stand_in(a) && is_stand_in(b);
    if is_stand_in(a) != is_stand_in(b) || both && !cfg!(target_os = "macos") {
        return true;
    }
    match (&a.path, &b.path) {
        (Some(a), Some(b)) => a == b,
        _ => a.program.is_none() || b.program.is_none() || a.program == b.program,
    }
}

pub(crate) fn clean_title(title: &str) -> Seen {
    let title = title.trim();
    if title.is_empty() {
        return Seen::Missing;
    }
    let length = title.chars().count();
    if length <= MAX_TITLE {
        return Seen::Text(title.to_string());
    }
    // Browsers put what kind of window it is at the end.
    let half = MAX_TITLE / 2;
    let start = title.chars().take(half - 1);
    let end = title.chars().skip(length - half);
    Seen::Text(start.chain(['\u{2026}']).chain(end).collect())
}

/// A web address that cannot be stored without its password is there all the same.
pub(crate) fn page_address(address: &str) -> Seen {
    match clean_address(address) {
        Some(address) => Seen::Text(address),
        None if is_web_address(address) => Seen::Unreadable,
        None => Seen::Missing,
    }
}

fn is_web_address(address: &str) -> bool {
    let start: String = address
        .trim_start()
        .chars()
        .filter(|c| !c.is_control())
        .take("https:".len())
        .collect();
    let start = start.to_ascii_lowercase();
    start.starts_with("http:") || start == "https:"
}

fn clean_address(address: &str) -> Option<String> {
    if address.len() > MAX_INPUT {
        return None;
    }
    // Browsers skip control characters and take any number of slashes, either
    // way round, so a password must be found behind those too.
    let address: String = address.chars().filter(|c| !c.is_control()).collect();
    let (scheme, rest) = address.trim().split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let rest = rest.trim_start_matches(['/', '\\']);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (host, page) = rest.split_at(end);
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if !is_host(host) {
        return None;
    }
    let clean = format!("{scheme}://{host}{page}");
    Some(clean.chars().take(MAX_ADDRESS).collect())
}

/// False for what no browser takes as a host, which could be the start of a
/// password with a `#` or a `/` in it.
fn is_host(host: &str) -> bool {
    let bracketed = host.strip_prefix('[').and_then(|host| host.split_once(']'));
    let name = match bracketed {
        Some((ip, _)) if ip.parse::<Ipv6Addr>().is_err() => return false,
        Some((_, after)) => after,
        None => host,
    };
    let port = name.split_once(':').map_or("", |(_, port)| port);
    !host.is_empty()
        && !host.contains(char::is_whitespace)
        && port.bytes().all(|b| b.is_ascii_digit())
}

/// The address in the header of the Windows `HTML Format`.
#[cfg(any(windows, test))]
pub(crate) fn address_in_html(data: &[u8]) -> Seen {
    data.split(|b| matches!(b, b'\r' | b'\n'))
        .filter(|line| !line.is_empty())
        .map_while(|line| {
            // The page itself begins at the first line that is not `Name:value`.
            let colon = line.iter().position(|b| *b == b':')?;
            let (name, value) = (&line[..colon], &line[colon + 1..]);
            name.iter()
                .all(u8::is_ascii_alphabetic)
                .then_some((name, value))
        })
        .find(|(name, _)| name.eq_ignore_ascii_case(b"SourceURL"))
        .map_or(Seen::Missing, |(_, value)| {
            page_address(&String::from_utf8_lossy(value))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> App {
        App {
            program: Some(name.to_string()),
            path: Some(format!("C:\\Apps\\{name}")),
        }
    }

    fn text(text: &str) -> Seen {
        Seen::Text(text.to_string())
    }

    fn source_of(app: App, front: App, window_title: Seen) -> Source {
        Source {
            program: app.program,
            path: app.path,
            front,
            window_title,
            page_address: Seen::Missing,
            guessed: false,
            remote: false,
            private: false,
        }
    }

    #[test]
    fn a_program_that_cannot_be_named_can_be_any() {
        let of = |owner: Option<&str>, front: &str| {
            let owner = owner.map(|name| (app(name), Seen::Missing));
            settle(owner, Front::Other(app(front), text("Letter")), true)
        };
        let (vault, mail) = (
            of(Some("vault.exe"), "mail.exe"),
            of(Some("mail.exe"), "x.exe"),
        );
        assert!(may_be_same_program(&vault, &vault));
        assert!(may_be_same_program(&vault, &of(Some("vault.exe"), "x.exe")));
        assert!(!may_be_same_program(&vault, &mail));
        let elsewhere = Source {
            path: Some("somewhere else/vault.exe".into()),
            ..vault.clone()
        };
        assert!(vault.path.is_some());
        assert!(!may_be_same_program(&vault, &elsewhere));

        assert!(may_be_same_program(&vault, &Source::default()));
        let only_named = Source {
            path: None,
            ..vault.clone()
        };
        assert!(may_be_same_program(&vault, &only_named));
        assert!(!may_be_same_program(&mail, &only_named));

        let unknown = of(None, "mail.exe");
        assert!(may_be_same_program(&vault, &unknown));
        assert!(may_be_same_program(&unknown, &vault));
        assert!(may_be_same_program(&unknown, &unknown));
        // Nothing else is ever known on macOS.
        let is_other = !may_be_same_program(&unknown, &of(None, "x.exe"));
        assert_eq!(is_other, cfg!(target_os = "macos"));
    }

    #[test]
    fn an_owner_with_a_window_is_not_mixed_with_the_window_in_front() {
        let title = text("office - Remote Desktop");
        let owner = (app("mstsc.exe"), title.clone());
        let front = Front::Other(app("notepad.exe"), text("notes.txt"));
        let source = source_of(app("mstsc.exe"), app("notepad.exe"), title);
        assert!(settle(Some(owner), front, true) == source);
    }

    #[test]
    fn a_helper_without_a_window_keeps_its_name_and_guesses_the_title() {
        let helper = (app("dictation.exe"), Seen::Missing);
        let front = Front::Other(app("winword.exe"), text("Letter"));
        let mut source = source_of(app("dictation.exe"), app("winword.exe"), text("Letter"));
        source.guessed = true;
        assert!(settle(Some(helper), front, true) == source);
    }

    #[test]
    fn an_unknown_owner_is_guessed_from_the_window_in_front() {
        let front = Front::Other(app("winword.exe"), text("Letter"));
        let mut source = source_of(app("winword.exe"), app("winword.exe"), text("Letter"));
        source.guessed = true;
        assert!(settle(None, front, true) == source);
    }

    #[test]
    fn a_name_without_a_title_is_a_guess_only_if_it_is_one() {
        let front = || Front::Other(app("winword.exe"), Seen::Missing);
        assert!(settle(None, front(), false).guessed);
        let owner = || Some((app("dictation.exe"), Seen::Missing));
        assert!(!settle(owner(), front(), false).guessed);
        let refused = Front::Other(app("winword.exe"), Seen::NotAllowed);
        assert!(!settle(owner(), refused, true).guessed);
    }

    #[test]
    fn an_owner_that_may_not_be_named_is_not_taken_for_the_app_in_front() {
        let owner = (App::default(), text("Vault"));
        let front = Front::Other(app("winword.exe"), text("Letter"));
        let source = source_of(App::default(), app("winword.exe"), text("Vault"));
        assert!(settle(Some(owner), front, true) == source);
    }

    #[test]
    fn our_own_window_in_front_does_not_tell_who_made_the_copy() {
        let ours = || Front::Own(app("hoardling.exe"));
        let unknown = |title| source_of(App::default(), App::default(), title);
        assert!(settle(None, ours(), true) == unknown(Seen::Unreadable));
        assert!(settle(None, ours(), false) == unknown(Seen::Missing));
        let nameless = (App::default(), text("Vault"));
        assert!(settle(Some(nameless), ours(), true) == unknown(text("Vault")));

        let helper = (app("dictation.exe"), Seen::Missing);
        let source = source_of(app("dictation.exe"), app("hoardling.exe"), Seen::Missing);
        assert!(settle(Some(helper), ours(), true) == source);
    }

    #[test]
    fn with_nothing_known_the_title_is_not_said_to_be_missing() {
        let source = |title| source_of(App::default(), App::default(), title);
        assert!(settle(None, Front::Unknown, true) == source(Seen::Unreadable));
        assert!(settle(None, Front::Unknown, false) == source(Seen::Missing));
        // This owner has been asked, and it has no window with a title.
        let helper = (app("dictation.exe"), Seen::Missing);
        let source = source_of(app("dictation.exe"), App::default(), Seen::Missing);
        assert!(settle(Some(helper), Front::Unknown, true) == source);
    }

    #[test]
    fn a_title_that_did_not_come_or_may_not_be_asked_for_stays_that() {
        for title in [Seen::Unreadable, Seen::NotAllowed] {
            let owner = (app("a.exe"), title.clone());
            let front = Front::Other(app("b.exe"), text("Letter"));
            assert!(settle(Some(owner), front, true).window_title == title);
            let front = Front::Other(app("b.exe"), title.clone());
            assert!(settle(None, front, true).window_title == title);
        }
    }

    #[test]
    fn titles_are_trimmed_and_cut_between_characters() {
        assert!(clean_title("  Inbox \n") == text("Inbox"));
        assert!(clean_title(" \t") == Seen::Missing);
        let long = "\u{1F600}".repeat(MAX_TITLE);
        assert!(clean_title(&long) == text(&long));
        let Seen::Text(cut) = clean_title(&format!("{long}{long}")) else {
            panic!("the title is gone");
        };
        assert_eq!(cut.chars().count(), MAX_TITLE);
    }

    #[test]
    fn a_long_title_keeps_its_beginning_and_its_end() {
        let title = format!("Inbox {} Private Browsing", "x".repeat(2 * MAX_TITLE));
        let Seen::Text(cut) = clean_title(&title) else {
            panic!("the title is gone");
        };
        assert!(cut.starts_with("Inbox "));
        assert!(cut.ends_with(" Private Browsing"));
    }

    #[test]
    fn an_address_that_cannot_be_shown_is_not_the_same_as_none() {
        for address in [
            "https://ann:pa#ss@example.com",
            " HTTP://ann:secret@/a",
            "https: //example.com",
        ] {
            assert_eq!(page_address(address), Seen::Unreadable, "{address}");
        }
        let endless = format!("https://example.com/{}", "a".repeat(MAX_INPUT));
        assert_eq!(page_address(&endless), Seen::Unreadable);
        for address in ["", "about:blank", "file:///C:/a.html", "httpsx://a"] {
            assert_eq!(page_address(address), Seen::Missing, "{address}");
        }
        assert!(page_address("https://a@example.com/") == text("https://example.com/"));
    }

    #[test]
    fn user_name_and_password_are_removed() {
        for (address, clean) in [
            ("https://ann:secret@example.com/a", "https://example.com/a"),
            ("https://ann@example.com:8080", "https://example.com:8080"),
            (
                "https://ann:p@ss@example.com?q=1",
                "https://example.com?q=1",
            ),
            ("HTTP://ann:secret@example.com#x", "http://example.com#x"),
            // Browsers accept all of these as the same kind of address.
            ("https:ann:secret@example.com/", "https://example.com/"),
            ("https:///ann:secret@example.com/", "https://example.com/"),
            (
                "https:\\\\ann:secret@example.com\\a",
                "https://example.com\\a",
            ),
            (
                "https:/\t/ann:sec\nret@example.com/",
                "https://example.com/",
            ),
        ] {
            assert_eq!(clean_address(address).as_deref(), Some(clean), "{address}");
        }
    }

    #[test]
    fn an_at_sign_after_the_host_stays() {
        for address in [
            "https://example.com/@ann",
            "https://example.com?to=ann@example.com",
            "https://example.com#a@b",
        ] {
            assert_eq!(clean_address(address).as_deref(), Some(address));
        }
    }

    #[test]
    fn only_web_pages_have_an_address() {
        for address in [
            "",
            "about:blank",
            "file:///C:/Users/ann/letter.html",
            "blob:https://ann:secret@example.com/1",
            "example.com",
            "https://",
            "https://ann:secret@/a",
        ] {
            assert_eq!(clean_address(address), None, "{address}");
        }
    }

    #[test]
    fn a_host_that_could_hide_a_password_is_refused() {
        for address in [
            "https: //ann:secret@example.com",
            "https://ann:pa#ss@example.com",
            "https://ann:pa/ss@example.com",
            "https://[ann:pa]#ss@example.com",
            "https://ann:pa]#ss@example.com",
        ] {
            assert_eq!(clean_address(address), None, "{address}");
        }
        for address in [
            "https://example.com:8080/a",
            "http://[::1]/a",
            "http://[2001:db8::1]:8080/a",
        ] {
            assert_eq!(clean_address(address).as_deref(), Some(address));
        }
    }

    #[test]
    fn an_endless_address_is_ignored() {
        let address = format!("https://example.com/{}", "a".repeat(MAX_INPUT));
        assert_eq!(clean_address(&address), None);
    }

    #[test]
    fn long_addresses_are_cut_after_the_password_is_gone() {
        let address = format!(
            "https://ann:{}@example.com/{}",
            "s".repeat(MAX_ADDRESS),
            "\u{e9}".repeat(MAX_ADDRESS)
        );
        let clean = clean_address(&address).unwrap();
        assert!(clean.starts_with("https://example.com/\u{e9}"));
        assert_eq!(clean.chars().count(), 2_000);
    }

    #[test]
    fn the_address_is_read_from_the_html_header() {
        let html = b"Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000200\r\n\
            SourceURL:https://ann:secret@example.com/page\r\n<html><body>hi</body></html>\0";
        let page = text("https://example.com/page");
        assert!(address_in_html(html) == page);
        let html = b"Version:1.0\nStartHTML:-1\nSourceURL:https://example.com/page\0";
        assert!(address_in_html(html) == page);
    }

    #[test]
    fn page_content_is_not_mistaken_for_the_header() {
        let html = b"Version:0.9\r\nStartHTML:0000000105\r\n<html><body>\r\n\
            SourceURL:https://example.com/\r\n</body></html>";
        assert_eq!(address_in_html(html), Seen::Missing);
        assert_eq!(address_in_html(b""), Seen::Missing);
        assert_eq!(address_in_html(b"\xff\xfe\0\0"), Seen::Missing);
        assert_eq!(address_in_html(b"SourceURL:\xff\xfe\r\n"), Seen::Missing);
    }
}
