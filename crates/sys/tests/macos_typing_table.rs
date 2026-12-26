//! Without the test harness, so that `remember_target` runs on the main thread.

#[cfg(target_os = "macos")]
fn main() {
    use hoardling_sys::macos::paste::{remember_target, target};
    use hoardling_sys::type_text::type_text;
    use std::time::Duration;

    remember_target();
    let target = target().expect("the desktop session has an app in front");
    let refusal = |text: &str| {
        // It stops from the start, so that nothing is typed even where it could be.
        let result = type_text(&target, text, Duration::ZERO, &mut || true);
        result.map_or_else(|error| error.to_string(), |_| String::new())
    };
    assert!(refusal("\u{1f600}").contains("keyboard layout"));
    // Every printable character of a US keyboard, one by one.
    let lacking: String = (' '..='~')
        .filter(|c| refusal(&c.to_string()).contains("keyboard layout"))
        .collect();
    assert_eq!(lacking, "", "not in the table of the US layout");
    println!("every printable ASCII character is in the typing table");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
