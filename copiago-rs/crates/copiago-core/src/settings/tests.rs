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
