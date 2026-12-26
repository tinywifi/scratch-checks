use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{env, error::Error, fs, io, process};

/// Where the translations are, one file for each language, as for the rest of the program.
const LANGUAGES: &str = "../app/lang";

fn main() {
    if let Err(error) = build() {
        eprintln!("{error}");
        process::exit(1);
    }
}

fn build() -> Result<(), Box<dyn Error>> {
    // The tests find elements through Slint's debug info, which a release build has no use for.
    let debug = env::var("PROFILE").is_ok_and(|profile| profile == "debug");
    let words = PathBuf::from(env::var("OUT_DIR")?).join("words");
    write_catalogues(&words)?;
    let config = slint_build::CompilerConfiguration::new()
        .with_debug_info(debug)
        .with_bundled_translations(&words)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("slint-project.json", config)?;
    Ok(())
}

/// Slint takes the words of `@tr` from gettext catalogues. They are the `[english]` table of each
/// language file.
fn write_catalogues(folder: &Path) -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed={LANGUAGES}");
    for file in fs::read_dir(LANGUAGES)? {
        let path = file?.path();
        let code = path.file_stem().and_then(|name| name.to_str());
        let Some(code) = code.filter(|code| *code != "en") else {
            continue;
        };
        let text = fs::read_to_string(&path)?;
        let document = text.parse::<toml_edit::DocumentMut>()?;
        let Some(words) = document
            .get("english")
            .and_then(|item| item.as_table_like())
        else {
            continue;
        };
        let mut catalogue =
            String::from("msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=UTF-8\\n\"\n\n");
        for (english, item) in words.iter() {
            let said = item.as_str().unwrap_or_default();
            catalogue += &format!("msgid {}\nmsgstr {}\n\n", quoted(english), quoted(said));
        }
        let into = folder.join(code).join("LC_MESSAGES");
        fs::create_dir_all(&into)?;
        let catalogue_file = into.join("hoardling-ui.po");
        fs::write(&catalogue_file, catalogue)?;
        // Slint tells Cargo to watch these. If they were newer than this build, Cargo would build the
        // window again every time.
        let made = fs::metadata(&path)?.modified()?;
        for written in catalogue_file.ancestors().take(4) {
            set_modified(written, made)?;
        }
    }
    Ok(())
}

fn set_modified(path: &Path, to: SystemTime) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000; // Without it no folder can be opened.
        options.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path)?.set_modified(to)
}

fn quoted(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", text.replace('\n', "\\n"))
}
