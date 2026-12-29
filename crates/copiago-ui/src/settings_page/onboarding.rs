//! Routing before the first pairing. The PC recorder is independent of setup.

use super::{ConnectionPhase, DriverState, SettingsEffect, SettingsState};

/// Settings can be opened from either side of the first-run choice or directly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsOrigin {
    Tray,
    Guide,
    History,
}

impl SettingsState {
    /// A pending additional phone is not the first-run choice.
    pub(super) fn unpaired(&self) -> bool {
        self.connection.device.is_none() && self.phones.is_empty()
    }

    pub(super) fn offer_pc_history(&self) -> bool {
        self.unpaired()
            && matches!(
                self.connection.phase,
                ConnectionPhase::Setup | ConnectionPhase::Error
            )
            && self.connection.driver != DriverState::Installing
    }

    /// Only skip the idle first-run prompt. Never hide an ongoing pairing,
    /// developer mode prompt, completion screen or a paired device's repair.
    pub fn start_in_pc_history(&self) -> bool {
        self.settings.pc_history && self.offer_pc_history()
    }

    pub(super) fn settings_back(&self) -> SettingsEffect {
        if self.offer_pc_history() {
            // Turning recording off must not take the user away from saved rows.
            match self.settings_origin {
                SettingsOrigin::History => return SettingsEffect::ShowHistory,
                SettingsOrigin::Guide => return SettingsEffect::ShowPairingGuide,
                SettingsOrigin::Tray if self.start_in_pc_history() => {
                    return SettingsEffect::ShowPcHistory;
                }
                SettingsOrigin::Tray => {}
            }
        }
        if self.connection.show_guide() && self.phones.iter().all(|phone| !phone.online) {
            SettingsEffect::ShowPairingGuide
        } else {
            SettingsEffect::ShowHistory
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::settings_page::{
        ConnectionState, PhoneView, SettingSwitch, SettingsAction, tests::Fixture,
    };
    use copiago_core::settings::SettingsChange;

    #[test]
    fn browsing_is_not_consent_and_only_pc_recording_survives_restart() {
        let fixture = Fixture::new();
        let start = || {
            let mut state = SettingsState::load(fixture.path(), "test");
            state.set_connection(ConnectionState {
                driver: DriverState::Missing,
                ..Default::default()
            });
            state
        };
        let now = Instant::now();
        let mut state = start();
        assert!(!state.start_in_pc_history());
        assert!(state.can_activate(SettingsAction::RequestPair));
        assert_eq!(
            state.activate(SettingsAction::ShareFiles, now),
            Some(SettingsEffect::ChooseShareFiles)
        );
        assert!(!state.settings().pc_history);
        assert!(state.can_activate(SettingsAction::InstallDriver));
        assert_eq!(state.settings_back(), SettingsEffect::ShowPairingGuide);
        assert_eq!(
            state.activate(SettingsAction::OpenPcHistory, now),
            Some(SettingsEffect::ShowPcHistory)
        );
        assert!(!state.settings().pc_history);
        assert!(!fixture.path().join("settings.json").exists());
        state.settings_origin = SettingsOrigin::History;
        assert_eq!(state.settings_back(), SettingsEffect::ShowHistory);

        let toggle = SettingsAction::Toggle(SettingSwitch::PcHistory);
        assert_eq!(
            state.activate(toggle, now),
            Some(SettingsEffect::SettingChanged(SettingsChange::PcHistory(
                true
            )))
        );
        let mut state = start();
        assert!(state.start_in_pc_history());
        assert!(!state.settings().history && !state.settings().push);
        assert_eq!(state.settings_back(), SettingsEffect::ShowPcHistory);
        assert_eq!(
            state.activate(SettingsAction::OpenPairingGuide, now),
            Some(SettingsEffect::ShowPairingGuide)
        );
        state.settings_origin = SettingsOrigin::Guide;
        assert_eq!(state.settings_back(), SettingsEffect::ShowPairingGuide);
        state.settings_origin = SettingsOrigin::History;
        assert_eq!(
            state.activate(toggle, now),
            Some(SettingsEffect::SettingChanged(SettingsChange::PcHistory(
                false
            )))
        );
        assert_eq!(state.settings_back(), SettingsEffect::ShowHistory);
        assert!(!start().start_in_pc_history());
    }

    #[test]
    fn recording_does_not_replace_setup_or_paired_recovery() {
        let fixture = Fixture::new();
        let mut state = SettingsState::load(fixture.path(), "test");
        state.settings.pc_history = true;
        state.settings_origin = SettingsOrigin::History;
        for phase in [
            ConnectionPhase::Pairing,
            ConnectionPhase::Connecting,
            ConnectionPhase::DeveloperMode,
            ConnectionPhase::RetryRequired,
        ] {
            state.set_connection(ConnectionState {
                phase,
                ..Default::default()
            });
            assert!(!state.start_in_pc_history());
            assert_eq!(state.settings_back(), SettingsEffect::ShowPairingGuide);
        }
        state.set_connection(ConnectionState {
            device: Some(Default::default()),
            phase: ConnectionPhase::RetryRequired,
            driver: DriverState::ServiceUnavailable,
            ..Default::default()
        });
        assert!(!state.can_activate(SettingsAction::OpenPcHistory));
        assert!(!state.can_activate(SettingsAction::ShareFiles));
        assert_eq!(state.settings_back(), SettingsEffect::ShowPairingGuide);
        state.set_connection(ConnectionState::default());
        state.phones.push(PhoneView {
            key: 1,
            title: "iPhone".into(),
            detail: String::new(),
            online: true,
            file_busy: false,
        });
        assert!(!state.can_activate(SettingsAction::OpenPcHistory));
        assert!(!state.can_activate(SettingsAction::ShareFiles));
        assert_eq!(state.settings_back(), SettingsEffect::ShowHistory);
    }
}
