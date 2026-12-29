use std::{
    env, fs,
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

use super::*;
use copiago_core::paths;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

pub(super) struct Fixture(PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        // A previous test process may have crashed and Windows can reuse its PID.
        loop {
            let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let parent = env::temp_dir();
            let directory = parent.join(format!(
                "copiago-settings-ui-test-{}-{sequence}",
                std::process::id()
            ));
            if directory.try_exists().expect("check fixture path") {
                continue;
            }
            paths::ensure_data_dir(&directory).expect("private clipboard settings fixture");
            return Self(directory);
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["A", "B"] {
            let profile = self.0.join(name);
            let _ = fs::remove_file(profile.join("settings.json"));
            let _ = fs::remove_dir(profile);
        }
        let _ = fs::remove_file(self.0.join("settings.json"));
        let _ = fs::remove_file(self.0.join("blocked"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn receive_folder_is_global_and_changes_only_after_confirmation() {
    let fixture = Fixture::new();
    let now = Instant::now();
    let mut a = SettingsState::load(fixture.path(), "");
    a.bind_profile(fixture.path().join("A"));
    let mut b = SettingsState::load(fixture.path(), "");
    b.bind_profile(fixture.path().join("B"));
    assert!(!a.can_activate(SettingsAction::TemporaryReceipts));
    assert_eq!(
        a.activate(SettingsAction::ChooseReceiveFolder, now),
        Some(SettingsEffect::ChooseReceiveFolder)
    );
    assert_eq!(a.settings().receive_folder, None);
    let path = PathBuf::from(r"D:\中文 目录");
    assert_eq!(
        a.complete_receive_folder(path.clone()),
        Some(SettingsEffect::SettingChanged(
            SettingsChange::ReceiveFolder(Some(path.clone()))
        ))
    );
    b.reload();
    assert_eq!(b.settings().receive_folder.as_ref(), Some(&path));
    assert!(!b.settings().history);
    assert_eq!(
        b.activate(SettingsAction::OpenReceiveFolder, now),
        Some(SettingsEffect::OpenReceiveFolder)
    );
    assert_eq!(
        b.activate(SettingsAction::ChangeReceiveFolder, now),
        Some(SettingsEffect::ChooseReceiveFolder)
    );
    // Cancelling a second picker leaves the original folder unchanged.
    assert_eq!(
        Settings::read(fixture.path()).unwrap().receive_folder,
        Some(path)
    );
    assert_eq!(
        b.activate(SettingsAction::TemporaryReceipts, now),
        Some(SettingsEffect::SettingChanged(
            SettingsChange::ReceiveFolder(None)
        ))
    );
    a.reload();
    assert_eq!(a.settings().receive_folder, None);
    assert!(!a.can_activate(SettingsAction::OpenReceiveFolder));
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
            SettingsAction::ChooseTheme(ThemePreference::Dark),
            SettingsChange::Theme(ThemePreference::Dark),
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
            theme: ThemePreference::Dark,
            history: true,
            relay: false,
            pc_history: true,
            file_shortcut: false,
            unified_file_shortcut: false,
            shortcut_revision: None,
            save_photos: false,
            save_synced_photos: false,
            zip_single_file: true,
            pull: false,
            push: true,
            pull_types: vec![SyncKind::Text, SyncKind::Image],
            push_types: vec![SyncKind::Text],
            push_marked: false,
            push_image_files: false,
            file_ask_mb: 0,
            receive_folder: None,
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

#[test]
fn failed_theme_write_keeps_previous_appearance_and_reports_error() {
    let fixture = Fixture::new();
    let blocked = fixture.path().join("blocked");
    fs::write(&blocked, "").unwrap();
    let mut state = SettingsState::load(blocked, "test");
    assert_eq!(
        state.activate(
            SettingsAction::ChooseTheme(ThemePreference::Dark),
            Instant::now()
        ),
        None
    );
    assert_eq!(state.settings().theme, ThemePreference::System);
    assert_eq!(
        state.notice().unwrap().render(Language::En),
        "Could not save the theme preference."
    );
}

#[test]
fn appearance_choices_and_guide_render_in_both_palettes() -> windows::core::Result<()> {
    use crate::{
        animation::{Animator, MotionPolicy},
        composition::{CompositionThread, PopupScene},
    };
    let fixture = Fixture::new();
    let _thread = CompositionThread::new()?;
    let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
    let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
    let now = Instant::now();
    let mut state = SettingsState::load(fixture.path(), "test");
    state.set_connection(ConnectionState {
        driver: DriverState::Missing,
        ..Default::default()
    });
    state.activate(SettingsAction::ShowFileShortcut, now);
    for (language, theme, caption) in [
        (LanguagePreference::En, ThemePreference::Dark, "Dark"),
        (LanguagePreference::ZhCn, ThemePreference::Light, "浅色"),
    ] {
        state.activate(SettingsAction::ChooseLanguage(language), now);
        let action = SettingsAction::ChooseTheme(theme);
        assert!(state.activate(action, now).is_some());
        assert_eq!(state.activate(action, now), None);
        scene.set_dark(theme == ThemePreference::Dark)?;
        let mut view = SettingsView::new(&scene, &animator, &state, SettingsScreen::Settings, now)?;
        assert!(
            view.controls(now)
                .any(|c| c.action == SettingsAction::confirm_qr_shortcut())
        );
        view.reveal(&animator, action, now)?;
        let choices: Vec<_> = view
            .controls(now)
            .filter(|c| matches!(c.action, SettingsAction::ChooseTheme(_)))
            .collect();
        assert_eq!(choices.len(), 3);
        for c in choices {
            assert_eq!(
                c.role,
                ControlRole::Choice {
                    selected: c.action == action
                }
            );
            assert!(c.enabled);
            if c.action == action {
                assert!(c.label.ends_with(caption));
            }
            let rect = c.bounds.unwrap();
            assert_eq!(
                view.hit_test(
                    windows_numerics::Vector2::new(rect.x + 4., rect.y + 4.),
                    now
                ),
                Some(c.action)
            );
        }
        view.restore_scroll(0., now)?;
        let guide =
            SettingsView::new(&scene, &animator, &state, SettingsScreen::PairingGuide, now)?;
        for (page, action) in [
            (&guide, SettingsAction::RequestPair),
            (&guide, SettingsAction::OpenPcHistory),
            (&guide, SettingsAction::ShareFiles),
            (&guide, SettingsAction::InstallDriver),
            (&view, SettingsAction::OpenPairingGuide),
            (&view, SettingsAction::Toggle(SettingSwitch::PcHistory)),
        ] {
            let mut controls = page.controls(now).filter(|c| c.action == action);
            let control = controls.next().unwrap();
            assert!(control.enabled && controls.next().is_none());
            if action == SettingsAction::OpenPcHistory {
                assert_eq!(
                    control.label,
                    if language == LanguagePreference::En {
                        "Use PC history"
                    } else {
                        "使用电脑历史"
                    }
                );
            }
            let rect = control.bounds.unwrap();
            assert_eq!(page.hit_test(rect.origin(), now), Some(action));
        }
    }
    Ok(())
}

#[test]
fn multi_device_controls_separate_shortcut_confirmation_from_shared_sync()
-> windows::core::Result<()> {
    use crate::{
        animation::{Animator, MotionPolicy},
        composition::{CompositionThread, PopupScene},
    };
    let fixture = Fixture::new();
    let _thread = CompositionThread::new()?;
    let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
    let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
    let now = Instant::now();
    let mut a = SettingsState::load(fixture.path(), "test");
    let mut b = SettingsState::load(fixture.path(), "test");
    a.bind_profile(fixture.path().join("A"));
    b.bind_profile(fixture.path().join("B"));
    a.set_connection(ConnectionState {
        phase: ConnectionPhase::Connected { wireless: true },
        device: Some(Default::default()),
        ..Default::default()
    });
    a.phones = (1..=2)
        .map(|key| PhoneView {
            key,
            title: format!("iPhone {key}"),
            detail: "iPhone 15 · USB".into(),
            online: true,
            file_busy: false,
        })
        .collect();
    let history = SettingsAction::Toggle(SettingSwitch::AllHistory);
    assert!(!a.switch(SettingSwitch::AllHistory).0);
    assert!(a.activate(history, now).is_some());
    b.reload();
    assert!(b.settings().history && b.settings().pc_history);
    assert!(
        a.activate(SettingsAction::Toggle(SettingSwitch::PcHistory), now)
            .is_some()
    );
    assert!(a.switch(SettingSwitch::AllHistory).0 && !a.settings().pc_history);
    assert!(a.activate(history, now).is_some());
    b.reload();
    assert!(!b.settings().history && !b.settings().pc_history);
    assert!(!a.settings().relay);
    assert!(
        a.activate(SettingsAction::Toggle(SettingSwitch::Relay), now)
            .is_some()
    );
    assert!(
        a.activate(SettingsAction::ConfirmUnifiedShortcut, now)
            .is_some()
    );
    b.reload();
    assert!(
        a.settings().unified_file_shortcut && !b.settings().file_shortcut && b.settings().relay
    );
    for managing in [None, Some(1)] {
        a.managing = managing;
        let mut view = SettingsView::new(&scene, &animator, &a, SettingsScreen::Settings, now)?;
        for target in [
            SettingsAction::AddPhone,
            SettingsAction::ManagePhone(1),
            SettingsAction::ManagePhone(2),
            SettingsAction::Toggle(SettingSwitch::Relay),
        ] {
            view.reveal(&animator, target, now)?;
            let control = view.controls(now).find(|c| c.action == target).unwrap();
            assert!(control.enabled);
            let bounds = control.bounds.unwrap();
            assert_eq!(view.hit_test(bounds.origin(), now), Some(target));
        }
        assert_eq!(
            view.controls(now)
                .any(|c| c.action == SettingsAction::ForgetDevice),
            managing.is_some()
        );
    }
    Ok(())
}

#[test]
fn multi_device_file_settings_open_under_the_selected_phone() -> windows::core::Result<()> {
    use crate::{
        animation::{Animator, MotionPolicy},
        composition::{CompositionThread, PopupScene},
    };
    let fixture = Fixture::new();
    let _thread = CompositionThread::new()?;
    let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
    let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
    let now = Instant::now();
    let mut state = SettingsState::load(fixture.path(), "test");
    state.set_connection(ConnectionState {
        phase: ConnectionPhase::Connected { wireless: true },
        device: Some(Default::default()),
        ..Default::default()
    });
    state.phones = (1..=2)
        .map(|key| PhoneView {
            key,
            title: format!("iPhone {key}"),
            detail: "Wi-Fi".into(),
            online: true,
            file_busy: false,
        })
        .collect();
    let manual = SettingsAction::FileMode(false);
    let zip = SettingsAction::Toggle(SettingSwitch::ZipSingleFile);
    let mut view = SettingsView::new(&scene, &animator, &state, SettingsScreen::Settings, now)?;
    assert!(!view.controls(now).any(|c| c.action == zip));
    for key in [1, 2] {
        state.managing = Some(key);
        view.update(&scene, &animator, &state, now)?;
        let actions: Vec<_> = view.controls(now).map(|c| c.action).collect();
        let index = |action| actions.iter().position(|a| *a == action).unwrap();
        let phone = SettingsAction::ManagePhone(key);
        assert!(index(phone) < index(manual));
        assert!(index(manual) < index(zip));
        assert!(index(zip) < index(SettingsAction::ForgetDevice));
        if key == 1 {
            assert!(index(zip) < index(SettingsAction::ManagePhone(2)));
        }
        assert_eq!(actions.iter().filter(|a| **a == zip).count(), 1);
        for action in [phone, manual, zip] {
            let bounds = view
                .controls(now)
                .find(|c| c.action == action)
                .unwrap()
                .bounds
                .unwrap();
            assert_eq!(view.hit_test(bounds.origin(), now), Some(action));
        }
    }
    state.managing = None;
    view.update(&scene, &animator, &state, now)?;
    assert!(!view.controls(now).any(|c| c.action == manual));
    let short = PopupScene::offscreen(crate::composition::PopupBounds::new(480., 460., 24.))?;
    let reduced = Animator::new(short.compositor(), MotionPolicy::Reduced)?;
    let mut compact = SettingsView::new(&short, &reduced, &state, SettingsScreen::Settings, now)?;
    state.managing = Some(2);
    compact.update(&short, &reduced, &state, now)?;
    for action in [SettingsAction::ManagePhone(2), zip] {
        let control = compact.controls(now).find(|c| c.action == action).unwrap();
        let rect = control.bounds.unwrap();
        assert!(rect.height >= 34.);
        assert_eq!(compact.hit_test(rect.origin(), now), Some(action));
    }
    state.phones.pop();
    for managing in [None, Some(1)] {
        state.managing = managing;
        view.update(&scene, &animator, &state, now)?;
        assert_eq!(view.controls(now).filter(|c| c.action == zip).count(), 1);
    }
    Ok(())
}

#[test]
fn only_live_wifi_confirms_the_cable_can_be_unplugged() {
    let mut connection = ConnectionState {
        phase: ConnectionPhase::Connected { wireless: false },
        first_connection: true,
        device: Some(DeviceInfo::default()),
        ..Default::default()
    };
    assert!(connection.pairing_result().1.contains("尝试"));
    assert!(
        !connection
            .default_detail()
            .render(Language::ZhCn)
            .contains("拔掉")
    );
    connection.detail = Some(message!(USB_WIFI_UNAVAILABLE));
    assert!(connection.pairing_result().1.contains("保持数据线"));
    connection.phase = ConnectionPhase::Connected { wireless: true };
    assert!(connection.pairing_result().1.contains("可以拔掉"));
    connection.phase = ConnectionPhase::Waiting;
    assert!(connection.pairing_complete());
    assert!(!connection.pairing_result().1.contains("拔掉"));
}

#[test]
fn explorer_menu_is_opt_in_and_only_changes_after_host_readback() {
    let fixture = Fixture::new();
    let mut settings = SettingsState::load(fixture.path(), "");
    let action = SettingsAction::Toggle(SettingSwitch::ExplorerMenu);
    let now = Instant::now();
    assert_eq!(settings.activate(action, now), None);
    settings.set_explorer_menu(Some(false));
    assert_eq!(
        settings.activate(action, now),
        Some(SettingsEffect::SetExplorerMenu(true))
    );
    assert_eq!(settings.switch(SettingSwitch::ExplorerMenu), (false, true));
    settings.set_explorer_menu(Some(true));
    assert_eq!(
        settings.activate(action, now),
        Some(SettingsEffect::SetExplorerMenu(false))
    );
    assert!(!settings.settings().pc_history);
}

#[test]
fn only_manifest_evidence_updates_the_current_phone() {
    let fixture = Fixture::new();
    let mut state = SettingsState::load(fixture.path(), "");
    let a = fixture.path().join("A");
    let b = fixture.path().join("B");
    for profile in [&a, &b] {
        Settings::update(profile, SettingsChange::ConfirmUnifiedShortcut).unwrap();
    }
    state.bind_profile(a.clone());
    assert_eq!(state.settings().shortcut_revision, None);
    state.observe_shortcut(Some([1, 2, 0]));
    state.bind_profile(b);
    assert_eq!(state.settings().shortcut_revision, None);
    state.observe_shortcut(Some([1, 1, 0]));
    state.bind_profile(a);
    assert_eq!(state.settings().shortcut_revision, Some([1, 2, 0]));
    state.observe_shortcut(None);
    state.reload();
    assert_eq!(state.settings().shortcut_revision, None);
    assert!(state.settings().unified_file_shortcut);
}

#[test]
fn photos_are_opt_in_per_phone_and_legacy_mode_clears_consent() {
    let fixture = Fixture::new();
    let mut state = SettingsState::load(fixture.path(), "");
    let a = fixture.path().join("A");
    let b = fixture.path().join("B");
    for profile in [&a, &b] {
        Settings::update(profile, SettingsChange::ConfirmUnifiedShortcut).unwrap();
    }
    let primary = SettingsAction::Toggle(SettingSwitch::SavePhotos);
    let automatic = SettingsAction::Toggle(SettingSwitch::SaveSyncedPhotos);
    let now = Instant::now();
    state.bind_profile(a.clone());
    assert!(!state.settings().save_photos);
    assert!(!state.can_activate(automatic));
    assert!(state.activate(primary, now).is_some());
    assert!(!state.settings().save_synced_photos);
    assert!(state.activate(automatic, now).is_some());
    state.bind_profile(b);
    assert!(!state.settings().save_photos && !state.settings().save_synced_photos);
    state.bind_profile(a.clone());
    assert!(state.settings().save_synced_photos);
    state.activate(primary, now);
    state.activate(primary, now);
    assert!(!state.settings().save_synced_photos);
    Settings::update(&a, SettingsChange::FileShortcut(true)).unwrap();
    state.reload();
    assert!(!state.can_activate(primary));
    assert!(!state.settings().save_photos && !state.settings().save_synced_photos);
    Settings::update(&a, SettingsChange::ConfirmUnifiedShortcut).unwrap();
    state.reload();
    assert!(!state.settings().save_photos);
}
