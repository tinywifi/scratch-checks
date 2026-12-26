/// Without the sentence macOS 15 gives no reason when it asks, or refuses.
#[test]
fn the_app_says_why_it_uses_the_local_network() {
    let plist = include_str!("../../../packaging/macos/Info.plist");
    let after = plist
        .split_once("<key>NSLocalNetworkUsageDescription</key>")
        .map(|(_, rest)| rest.trim_start());
    assert!(after.is_some_and(|rest| rest.starts_with("<string>Hoardling ")));
}

/// A tag can be moved to other code, a commit cannot.
#[test]
fn every_action_is_named_by_its_commit() {
    let workflows = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.github/workflows");
    for file in std::fs::read_dir(workflows).unwrap() {
        let path = file.unwrap().path();
        for line in std::fs::read_to_string(&path).unwrap().lines() {
            let Some((_, used)) = line.split_once("uses: ") else {
                continue;
            };
            let pinned = used.split_once('@').is_some_and(|(_, after)| {
                after.split_once(" # v").is_some_and(|(commit, _)| {
                    commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit())
                })
            });
            assert!(pinned, "{}: {used}", path.display());
        }
    }
}
