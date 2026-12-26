use std::{env, fs, io, path::Path};

fn main() {
    // The tests that draw their own window find elements through Slint's debug info.
    if env::var("PROFILE").is_ok_and(|profile| profile == "debug") {
        println!("cargo:rustc-env=SLINT_EMIT_DEBUG_INFO=1");
    }
    write_update_key();
}

// Puts packaging/update.pub, the public key for updates, into the program. A
// build made while the owner has not added that file has no update check.
fn write_update_key() {
    // The folder, so that adding or removing the file is noticed.
    println!("cargo:rerun-if-changed=../../packaging");
    let file = match fs::read_to_string("../../packaging/update.pub") {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => panic!("cannot read packaging/update.pub: {e}"),
    };
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    fs::write(Path::new(&out).join("update_key.rs"), format!("{file:?}"))
        .expect("cannot write to OUT_DIR");
}
