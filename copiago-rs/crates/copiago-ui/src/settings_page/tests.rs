use std::{
    env, fs,
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

use super::*;
use copiago_core::paths;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let parent = env::temp_dir();
        let directory = parent.join(format!(
            "copiago-settings-ui-test-{}-{sequence}",
            std::process::id()
        ));
        assert!(!directory.exists());
        paths::ensure_data_dir(&directory).expect("private clipboard settings fixture");
        Self(directory)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // All immediate children are files created by these tests.
        let _ = fs::remove_file(self.0.join("settings.json"));
        let _ = fs::remove_file(self.0.join("blocked"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn paired_retry_survives_background_attempts_but_not_setup_or_success() {
    let fixture = Fixture::new();
    let mut state = SettingsState::load(fixture.path(), "test");
    let mut connection = ConnectionState {
        device: Some(DeviceInfo::default()),
        phase: ConnectionPhase::Connecting,
        ..Default::default()
    };
    state.set_connection(connection.clone());
    assert!(!state.can_activate(SettingsAction::Retry));
    assert_eq!(state.connection_status(), Status::Connecting);
    connection.phase = ConnectionPhase::Waiting;
    connection.detail = Some(message!("等待 iPhone 连接"));
    state.set_connection(connection.clone());
    assert!(state.can_activate(SettingsAction::Retry));
    assert_eq!(state.connection_status(), Status::Reconnecting);
    connection.phase = ConnectionPhase::Connecting;
    connection.detail = None;
    state.set_connection(connection.clone());
    assert!(state.can_activate(SettingsAction::Retry));
    assert_eq!(state.retry_hint(), Some(&message!("等待 iPhone 连接")));
    assert_eq!(state.connection_status(), Status::Reconnecting);
    connection.phase = ConnectionPhase::Connected { wireless: true };
    state.set_connection(connection.clone());
    assert!(!state.can_activate(SettingsAction::Retry));
    assert!(state.retry_hint().is_none());
    assert_eq!(state.connection_status(), Status::Connected);

    // Resuming the PC can jump directly from connected to dialing again.
    connection.phase = ConnectionPhase::Connecting;
    state.set_connection(connection.clone());
    assert_eq!(state.connection_status(), Status::Reconnecting);
    connection.device = None;
    state.set_connection(connection);
    assert_eq!(state.connection_status(), Status::Connecting);
    assert!(state.retry_hint().is_none());
    assert!(!state.can_activate(SettingsAction::Retry));
}

#[test]
fn file_shortcut_requires_confirmation_and_can_be_reinstalled() {
    let fixture = Fixture::new();
    let now = Instant::now();
    fs::write(
        fixture.path().join("settings.json"),
        br#"{"file_shortcut":true,"file_shortcut_confirmed":true}"#,
    )
    .unwrap();
    let mut state = SettingsState::load(fixture.path(), "test");
    let toggle = SettingsAction::Toggle(SettingSwitch::FileShortcut);
    assert!(!state.settings().file_shortcut);
    assert!(state.settings().zip_single_file);
    assert_eq!(state.activate(toggle, now), None);
    assert!(state.shortcut_setup);
    assert!(!state.settings().file_shortcut);
    state.activate(SettingsAction::CancelFileShortcut, now);
    assert!(!state.shortcut_setup);
    state.activate(SettingsAction::ShowFileShortcut, now);
    state.activate(SettingsAction::ConfirmFileShortcut, now);
    assert!(state.settings().file_shortcut);
    assert!(!state.settings().unified_file_shortcut);
    state.activate(SettingsAction::ShowFileShortcut, now);
    state.activate(SettingsAction::confirm_qr_shortcut(), now);
    state.reload();
    assert!(state.settings().file_shortcut && state.settings().unified_file_shortcut);
    assert!(!state.shortcut_setup);
    state.activate(SettingsAction::ShowFileShortcut, now);
    assert_eq!(
        state.activate(SettingsAction::confirm_qr_shortcut(), now),
        None
    );
    assert!(!state.shortcut_setup);
    state.activate(SettingsAction::ShowFileShortcut, now);
    assert!(state.shortcut_setup);
    state.activate(SettingsAction::CancelFileShortcut, now);
    assert!(state.settings().file_shortcut);
    state.activate(SettingsAction::Toggle(SettingSwitch::ZipSingleFile), now);
    state.reload();
    assert!(!state.settings().zip_single_file);
    assert!(state.settings().file_shortcut);
    state.activate(toggle, now);
    assert!(!state.settings().file_shortcut);
    assert!(!state.settings().unified_file_shortcut);
    state.activate(SettingsAction::ConfirmFileShortcut, now);
    assert!(state.settings().file_shortcut && !state.settings().unified_file_shortcut);
}

#[test]
fn writes_each_json_setting_using_the_python_schema() {
    let fixture = Fixture::new();
    let path = fixture.path();
    fs::write(
        path.join("settings.json"),
        br#"{"legacy_option":{"keep":true}}"#,
    )
    .unwrap();
    let now = Instant::now();
    let mut state = SettingsState::load(path, "2.0.0-beta");
    for (action, change) in [
        (
            SettingsAction::Toggle(SettingSwitch::Pull),
            SettingsChange::Pull(false),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::Push),
            SettingsChange::Push(true),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::History),
            SettingsChange::History(true),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::PcHistory),
            SettingsChange::PcHistory(true),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::Notifications),
            SettingsChange::Notifications(false),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::UpdateCheck),
            SettingsChange::UpdateCheck(false),
        ),
        (
            SettingsAction::Toggle(SettingSwitch::PushMarked),
            SettingsChange::PushMarked(false),
        ),
        (
            SettingsAction::ToggleType(SyncDirection::ToPc, SyncKind::File),
            SettingsChange::PullTypes(vec![SyncKind::Text, SyncKind::Image]),
        ),
        (
            SettingsAction::ToggleType(SyncDirection::ToPhone, SyncKind::Image),
            SettingsChange::PushTypes(vec![SyncKind::Text]),
        ),
        (
            SettingsAction::ChooseFileAskMb(0),
            SettingsChange::FileAskMb(0),
        ),
        (
            SettingsAction::ChooseLanguage(LanguagePreference::ZhCn),
            SettingsChange::Language(LanguagePreference::ZhCn),
        ),
    ] {
        assert_eq!(
            state.activate(action, now),
            Some(SettingsEffect::SettingChanged(change))
        );
        assert_eq!(state.settings(), &Settings::read(path).unwrap());
    }
    assert_eq!(
        state.settings(),
        &Settings {
            language: LanguagePreference::ZhCn,
            history: true,
            pc_history: true,
            file_shortcut: false,
            unified_file_shortcut: false,
            zip_single_file: true,
            pull: false,
            push: true,
            pull_types: vec![SyncKind::Text, SyncKind::Image],
            push_types: vec![SyncKind::Text],
            push_marked: false,
            file_ask_mb: 0,
            notifications: false,
            update_check: false,
        }
    );
    assert!(
        fs::read_to_string(path.join("settings.json"))
            .unwrap()
            .contains(r#""legacy_option":{"keep":true}"#)
    );
    assert_eq!(state.settings(), SettingsState::load(path, "").settings());

    for value in [10, 20, 50, 0] {
        assert_eq!(
            state.activate(SettingsAction::ChooseFileAskMb(value), now),
            Some(SettingsEffect::SettingChanged(SettingsChange::FileAskMb(
                value
            ))),
        );
    }
    for preference in [LanguagePreference::En, LanguagePreference::System] {
        assert!(
            state
                .activate(SettingsAction::ChooseLanguage(preference), now)
                .is_some()
        );
        assert_eq!(state.language(), preference.resolve());
    }
}

#[test]
fn forget_requires_another_click_in_three_seconds_and_waits_for_worker() {
    let fixture = Fixture::new();
    let mut state = SettingsState::load(fixture.path(), "");
    assert!(!state.can_activate(SettingsAction::ForgetDevice));
    state.set_connection(ConnectionState {
        device: Some(DeviceInfo::default()),
        ..ConnectionState::default()
    });
    let now = Instant::now();
    let forget = SettingsAction::ForgetDevice;
    assert_eq!(state.activate(forget, now), None);
    let deadline = state.confirmation_deadline().unwrap();
    assert_eq!(deadline, now + Duration::from_secs(3));
    assert!(!state.expire_confirmation(now));
    assert!(state.expire_confirmation(deadline));
    assert!(!state.confirming_forget(deadline));
    assert_eq!(state.activate(forget, deadline), None);
    assert_eq!(
        state.activate(SettingsAction::Back, deadline),
        Some(SettingsEffect::ShowHistory)
    );
    assert_eq!(state.activate(forget, deadline), None);
    assert_eq!(
        state.activate(forget, deadline + Duration::from_millis(2999)),
        Some(SettingsEffect::ForgetDevice)
    );
    assert!(!state.can_activate(forget));
    assert!(state.connection().device.is_some());
    state.complete_forget(false);
    assert!(state.can_activate(forget));
    assert!(state.notice().is_some());
    state.activate(forget, deadline);
    assert_eq!(
        state.activate(forget, deadline),
        Some(SettingsEffect::ForgetDevice)
    );
    state.complete_forget(true);
    assert!(state.connection().show_guide());
    assert_eq!(state.connection().phase, ConnectionPhase::Setup);
    assert_eq!(
        state.activate(SettingsAction::Back, now),
        Some(SettingsEffect::ShowPairingGuide)
    );
}

#[test]
fn choosing_a_file_mode_goes_through_the_shortcut_setup() {
    let fixture = Fixture::new();
    let now = Instant::now();
    let mut state = SettingsState::load(fixture.path(), "test");
    let automatic = SettingsAction::FileMode(true);
    let manual = SettingsAction::FileMode(false);
    assert!(!state.settings().file_shortcut);
    // Manual is already chosen.
    assert_eq!(state.file_mode_action(false), None);
    assert_eq!(state.activate(manual, now), None);
    // Automatic shows the setup but does not switch until confirmed.
    assert_eq!(state.activate(automatic, now), None);
    assert!(state.shortcut_setup && !state.settings().file_shortcut);
    assert_eq!(state.file_mode_action(true), None);
    // Going back to manual closes the setup.
    state.activate(manual, now);
    assert!(!state.shortcut_setup && !state.settings().file_shortcut);
    state.activate(automatic, now);
    state.activate(SettingsAction::ConfirmFileShortcut, now);
    assert!(state.settings().file_shortcut);
    assert_eq!(state.file_mode_action(true), None);
    assert!(state.activate(manual, now).is_some());
    assert!(!state.settings().file_shortcut);
}
