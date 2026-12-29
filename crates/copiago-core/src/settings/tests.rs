use std::env;
use std::sync::Barrier;
use std::thread;

use super::*;
use crate::paths::RunMode;
use crate::test_support::TestDir;

#[test]
fn simultaneous_updates_to_different_keys_are_retained() {
    let dir = TestDir::new();
    let barrier = Barrier::new(2);
    thread::scope(|thread| {
        for change in [SettingsChange::History(true), SettingsChange::Pull(false)] {
            let barrier = &barrier;
            let data = dir.path();
            thread.spawn(move || {
                barrier.wait();
                Settings::update(data, change).unwrap();
            });
        }
    });
    let settings = Settings::read(dir.path()).unwrap();
    assert!(settings.history);
    assert!(!settings.pull);
}

#[test]
#[ignore = "requires ICB_DATA_DIR to point to an existing Python installation's data folder"]
fn reads_installed_python_settings() {
    assert!(
        env::var_os("ICB_DATA_DIR").is_some_and(|path| !path.is_empty()),
        "set ICB_DATA_DIR to the installed user data directory"
    );
    let data = paths::data_dir(RunMode::Packaged).expect("resolve ICB_DATA_DIR");
    let path = data.join(FILE_NAME);
    let before = fs::read(&path).expect("read installed settings.json");
    assert!(
        Settings::read(&data).is_ok(),
        "installed settings.json did not parse"
    );
    assert!(
        fs::read(path).is_ok_and(|after| after == before),
        "installed settings.json changed during verification"
    );
}

#[test]
fn theme_defaults_to_system_and_round_trips_without_changing_legacy_data() {
    let dir = TestDir::new();
    let path = dir.path().join(FILE_NAME);
    for input in [
        r#"{"push":true}"#,
        r#"{"theme":false}"#,
        r#"{"theme":"future"}"#,
    ] {
        fs::write(&path, input).unwrap();
        assert_eq!(
            Settings::read(dir.path()).unwrap().theme,
            ThemePreference::System
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), input);
    }
    fs::write(&path, r#"{"push":true,"extra":[123]}"#).unwrap();
    for theme in [
        ThemePreference::Dark,
        ThemePreference::Light,
        ThemePreference::System,
    ] {
        let updated = Settings::update(dir.path(), SettingsChange::Theme(theme)).unwrap();
        assert_eq!(updated.theme, theme);
        assert!(updated.push);
        assert_eq!(Settings::read(dir.path()).unwrap(), updated);
        assert_eq!(read_document(&path).unwrap()["extra"].get(), "[123]");
    }
}

#[test]
fn explorer_group_sync_requires_its_own_opt_in() -> io::Result<()> {
    let dir = TestDir::new();
    assert!(!Settings::default().push_image_files);
    assert!(!Settings::update(dir.path(), SettingsChange::Push(true))?.push_image_files);
    Settings::update(dir.path(), SettingsChange::PushImageFiles(true))?;
    let saved = Settings::read(dir.path())?;
    assert!(saved.push_image_files && saved.push && !saved.pc_history);
    assert!(!Settings::update(dir.path(), SettingsChange::PushImageFiles(false))?.push_image_files);
    Ok(())
}
