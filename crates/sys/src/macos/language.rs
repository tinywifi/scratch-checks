use objc2_foundation::NSLocale;

pub fn ui_languages() -> Vec<String> {
    // A caller's thread may have no pool of its own.
    objc2::rc::autoreleasepool(|_| {
        let tags = NSLocale::preferredLanguages();
        tags.iter().map(|tag| tag.to_string()).collect()
    })
}
