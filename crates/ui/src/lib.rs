//! What Slint makes of `ui/`, and nothing else. It takes long to compile and much memory, so it is
//! done once for the app and its tests, and not again after a change in the app.

slint::include_modules!();
