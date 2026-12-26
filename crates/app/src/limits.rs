//! The limits that were in force last. The settings file can be changed by hand, lost, or come from
//! another computer, and what a stricter limit deletes does not come back.

use crate::lang::Lang;
use crate::log;
use crate::settings::{MOST_BACKUPS, ScheduledBackup, Settings, replace_private};
use crate::settings_view::{Question, hold_back};
use std::path::Path;
use std::{fs, io};
use toml_edit::DocumentMut;

const FILE: &str = "limits.toml";
const LIMITS: [&str; 5] = [
    "max-clips",
    "max-age-days",
    "max-history-mb",
    "kind-limits",
    "scheduled-backup",
];

/// Puts the old limits in the place of stricter ones, which ask first. To be called at each start,
/// before anything goes by the settings.
pub(crate) fn check(dir: &Path, settings: &mut Settings, lang: &Lang) -> Vec<Question> {
    let last = match fs::read_to_string(dir.join(FILE)) {
        Ok(text) => read(&text),
        // The first start.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => None,
    };
    // Nobody knows what was in force, so every limit has to ask.
    let last = last.unwrap_or_else(|| Settings {
        max_clips: None,
        scheduled_backup: ScheduledBackup {
            keep: MOST_BACKUPS,
            ..ScheduledBackup::default()
        },
        ..Settings::default()
    });
    hold_back(&last, settings, lang)
}

/// Remembers the limits that are in force.
pub(crate) fn keep(dir: &Path, settings: &Settings) {
    // The folder of the backups is nobody's business here.
    let backup = ScheduledBackup {
        keep: settings.scheduled_backup.keep,
        ..ScheduledBackup::default()
    };
    let limits = Settings {
        scheduled_backup: backup,
        ..settings.clone()
    };
    let lines = LIMITS.iter().filter_map(|id| {
        let value = limits.get(id)?;
        Some(format!("{} = {}\n", id.replace('-', "_"), value))
    });
    let text: String = lines.collect();
    let path = dir.join(FILE);
    if fs::read_to_string(&path).is_ok_and(|old| old == text) {
        return;
    }
    if let Err(e) = replace_private(&path, text.as_bytes()) {
        log::note("settings", &format!("the limits were not noted: {e}"));
    }
}

fn read(text: &str) -> Option<Settings> {
    let file: DocumentMut = text.parse().ok()?;
    let mut settings = Settings::default();
    for id in LIMITS {
        let value = file.get(&id.replace('-', "_"))?.as_value()?;
        settings.set(id, value.clone()).ok()?;
    }
    Some(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(dir: &Path, settings: &mut Settings) -> usize {
        check(dir, settings, &Lang::new("en", &[])).len()
    }

    fn with(change: impl FnOnce(&mut Settings)) -> Settings {
        let mut settings = Settings::default();
        change(&mut settings);
        settings
    }

    /// One that has every limit.
    fn limited() -> Settings {
        with(|settings| {
            settings.max_clips = Some(400);
            settings.max_age_days = Some(90);
            settings.max_history_mb = Some(500);
            settings.kind_limits.image = Some(30);
            settings.scheduled_backup.keep = 7;
        })
    }

    #[test]
    fn the_first_start_takes_the_settings_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = with(|settings| settings.max_clips = Some(5));
        assert_eq!(asked(dir.path(), &mut settings), 0);
        assert_eq!(settings.max_clips, Some(5));
    }

    #[test]
    fn what_was_in_force_asks_nothing_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        for settings in [
            limited(),
            Settings::default(),
            with(|settings| settings.max_clips = None),
        ] {
            keep(dir.path(), &settings);
            let mut next = settings.clone();
            assert_eq!(asked(dir.path(), &mut next), 0);
            assert!(next == settings);
        }
    }

    #[test]
    fn each_stricter_limit_stays_out_of_force_and_asks() {
        type Change = fn(&mut Settings);
        let stricter: [Change; 7] = [
            |settings| settings.max_clips = Some(399),
            |settings| settings.max_age_days = Some(89),
            |settings| settings.max_history_mb = Some(499),
            |settings| settings.kind_limits.image = Some(29),
            |settings| settings.kind_limits.files = Some(1),
            |settings| settings.kind_limits.other = Some(1),
            |settings| settings.scheduled_backup.keep = 6,
        ];
        let dir = tempfile::tempdir().unwrap();
        let old = limited();
        keep(dir.path(), &old);
        for (at, change) in stricter.into_iter().enumerate() {
            let mut settings = old.clone();
            change(&mut settings);
            assert_eq!(asked(dir.path(), &mut settings), 1, "{at}");
            assert!(settings == old, "{at}");
        }

        // All at once, next to one that keeps more and something that is no limit.
        let mut settings = old.clone();
        for change in stricter {
            change(&mut settings);
        }
        settings.max_history_mb = Some(600);
        settings.sound_on_copy = true;
        assert_eq!(asked(dir.path(), &mut settings), 6);
        let kept = Settings {
            max_history_mb: Some(600),
            sound_on_copy: true,
            ..old
        };
        assert!(settings == kept);
    }

    #[test]
    fn a_file_that_nobody_can_read_makes_every_limit_ask() {
        let dir = tempfile::tempdir().unwrap();
        for damaged in ["", "max_clips = 5", "max_clips = ["] {
            fs::write(dir.path().join(FILE), damaged).unwrap();
            let mut settings = limited();
            assert_eq!(asked(dir.path(), &mut settings), 5, "{damaged}");
            assert_eq!(settings.max_clips, None);
            assert_eq!(settings.max_age_days, None);
            assert_eq!(settings.max_history_mb, None);
            assert_eq!(settings.kind_limits.image, None);
            assert_eq!(settings.scheduled_backup.keep, MOST_BACKUPS);
        }
    }

    #[test]
    fn the_folder_of_the_backups_is_not_noted() {
        let dir = tempfile::tempdir().unwrap();
        let settings = with(|settings| settings.scheduled_backup.folder = "/a/secret".into());
        keep(dir.path(), &settings);
        let text = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!text.contains("secret"), "{text}");
    }
}
