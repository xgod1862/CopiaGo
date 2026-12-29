//! Connection and settings state for the popup. The application executes platform and
//! device effects after activation and feeds their results back to this state.

use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use copiago_core::{
    DeviceInfo,
    ddi::{DdiStage, Progress},
    i18n::{Language, LanguagePreference, Message, message},
    settings::{
        FILE_ASK_MB_CHOICES, PULL_TYPES, PUSH_TYPES, Settings, SettingsChange, SyncKind,
        ThemePreference,
    },
};

use crate::components::Status;

mod onboarding;
mod update;
mod view;
pub use onboarding::SettingsOrigin;
pub use update::{UpdatePackage, UpdateStage, UpdateState, format_size};
pub use view::{ControlInfo, ControlRole, SettingsLayout, SettingsScreen, SettingsView};

const FORGET_WINDOW: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingSwitch {
    FileShortcut,
    SavePhotos,
    SaveSyncedPhotos,
    ZipSingleFile,
    Pull,
    Push,
    PushImageFiles,
    PushMarked,
    Relay,
    History,
    PcHistory,
    AllHistory,
    Startup,
    ExplorerMenu,
    Notifications,
    UpdateCheck,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncDirection {
    ToPc,
    ToPhone,
}

impl SyncDirection {
    pub fn choices(self) -> &'static [SyncKind] {
        match self {
            Self::ToPc => &PULL_TYPES,
            Self::ToPhone => &PUSH_TYPES,
        }
    }

    pub fn selected(self, settings: &Settings) -> &[SyncKind] {
        match self {
            Self::ToPc => &settings.pull_types,
            Self::ToPhone => &settings.push_types,
        }
    }
}

/// A control's stable identity and the action sent by input or accessibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsAction {
    AddPhone,
    ManagePhone(i64),
    ShowFileShortcut,
    ToggleFolderHelp,
    ConfirmFileShortcut,
    ConfirmUnifiedShortcut,
    CancelFileShortcut,
    /// Choose how files reach the iPhone: `true` saves them with the
    /// shortcut, `false` places them on the clipboard for a manual paste.
    FileMode(bool),
    Toggle(SettingSwitch),
    ChooseLanguage(LanguagePreference),
    ChooseTheme(ThemePreference),
    ToggleType(SyncDirection, SyncKind),
    ChooseFileAskMb(u8),
    TemporaryReceipts,
    ChooseReceiveFolder,
    ChangeReceiveFolder,
    OpenReceiveFolder,
    RequestPair,
    Retry,
    ForgetDevice,
    InstallDriver,
    OpenAppleDevicesStore,
    FinishPairing,
    /// Open the release page in the browser.
    OpenUpdate,
    /// Start downloading the package, or retry after a failure.
    DownloadUpdate,
    /// Cancel the download or the install confirmation.
    CancelUpdate,
    /// Ask to confirm that CopiaGo may close for the installer.
    InstallUpdate,
    ConfirmInstall,
    /// Show the saved portable ZIP in File Explorer.
    RevealUpdate,
    /// Exit so the portable files can be replaced.
    QuitForUpdate,
    /// Copy a diagnostic report to the clipboard without syncing it to the iPhone.
    CopyDiagnostics,
    /// Copy the report and open a prefilled GitHub issue form.
    ReportIssue,
    OpenSettings,
    /// Browse local records. Recording requires a separate opt-in.
    OpenPcHistory,
    ShareFiles,
    OpenPairingGuide,
    Back,
    Close,
}

impl SettingsAction {
    /// All published installation targets support V2. This is the user's
    /// protocol choice, not a detected version of the shortcut on the phone.
    pub fn confirm_qr_shortcut() -> Self {
        Self::ConfirmUnifiedShortcut
    }
}

/// Work for the host after a successful activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsEffect {
    /// The new setting is already on disk. Apply any live effects to the tray,
    /// clipboard watcher, history, or update checker using the updated Settings.
    SettingChanged(SettingsChange),
    ChooseReceiveFolder,
    OpenReceiveFolder,
    /// Use the host's Run registry adapter, then call complete_startup.
    SetStartupEnabled(bool),
    SetExplorerMenu(bool),
    RequestPair,
    Retry,
    /// Send the forget command. Call complete_forget when it has succeeded or failed.
    ForgetDevice,
    InstallDriver,
    OpenAppleDevicesStore,
    ShowHistory,
    ShowPcHistory,
    ChooseShareFiles,
    ShowPairingGuide,
    OpenUpdate,
    DownloadUpdate,
    CancelUpdate,
    InstallUpdate,
    ConfirmInstall,
    RevealUpdate,
    QuitForUpdate,
    CopyDiagnostics,
    ReportIssue,
    ShowSettings,
    Close,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StartupState {
    #[default]
    Unavailable,
    Available {
        enabled: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DriverState {
    #[default]
    Ready,
    Missing,
    /// Installed support is unreachable or failed to enumerate devices.
    ServiceUnavailable,
    /// Windows sees the phone on USB, but Apple's USB driver is not working for it.
    UsbDriver,
    /// Only the Microsoft Store edition of Apple Devices is installed and its device
    /// process is not running or not answering. Opening the app starts it again.
    AppleDevicesApp,
    Installing,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConnectionPhase {
    #[default]
    Setup,
    Pairing,
    Connecting,
    Waiting,
    DeveloperMode,
    RetryRequired,
    Connected {
        wireless: bool,
    },
    Error,
}

impl ConnectionPhase {
    pub fn busy(self) -> bool {
        matches!(self, Self::Pairing | Self::Connecting)
    }

    pub fn can_continue(self) -> bool {
        matches!(self, Self::DeveloperMode | Self::RetryRequired)
    }
}

/// USB is usable, but repeated wireless attempts have already failed.
pub const USB_WIFI_UNAVAILABLE: &str = "已通过 USB 连接。无线连接暂不可用，请保持数据线连接。";

/// Snapshot supplied by the host from device status, prompts, and setup progress.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnectionState {
    pub phase: ConnectionPhase,
    /// Defer translation until rendering so a visible prompt follows the language setting.
    pub detail: Option<Message>,
    /// Set during the current busy phase and clear when the operation moves on.
    pub progress: Option<(DdiStage, Progress)>,
    /// Some (possibly with empty fields) after a device is paired. On the first
    /// setup, supply this and first_connection together when the connection succeeds.
    pub device: Option<DeviceInfo>,
    pub first_connection: bool,
    pub driver: DriverState,
}

impl ConnectionState {
    /// A saved pairing can have an unfinished first connection after an upgrade.
    /// Let the user start interactive recovery while ordinary reconnects continue.
    pub fn can_retry(&self) -> bool {
        self.phase.can_continue()
            || (self.device.is_some() && self.phase == ConnectionPhase::Waiting)
    }

    /// Stuck states in which the guide offers to copy diagnostics or report an issue.
    /// The first prompt to connect a phone is not stuck; a changed Setup detail is.
    pub fn needs_help(&self) -> bool {
        if self.phase.busy() || self.driver == DriverState::Installing {
            return false;
        }
        let failed_setup = self.phase == ConnectionPhase::Setup
            && self
                .detail
                .as_ref()
                .is_some_and(|detail| *detail != self.default_detail());
        failed_setup
            || self.driver != DriverState::Ready
            || matches!(
                self.phase,
                ConnectionPhase::Waiting
                    | ConnectionPhase::DeveloperMode
                    | ConnectionPhase::RetryRequired
                    | ConnectionPhase::Error
            )
    }

    pub fn pairing_complete(&self) -> bool {
        self.first_connection && self.device.is_some()
    }

    /// Completion can outlive the transport that finished setup.
    fn pairing_result(&self) -> (&'static str, &'static str) {
        match self.phase {
            ConnectionPhase::Connected { wireless: true } => {
                ("已通过 Wi-Fi 连接", "现在可以拔掉数据线，继续无线同步。")
            }
            ConnectionPhase::Connected { wireless: false } => {
                let hint = if self.detail.as_ref().and_then(Message::literal_text)
                    == Some(USB_WIFI_UNAVAILABLE)
                {
                    "暂未通过 Wi-Fi 连接，请保持数据线连接。"
                } else {
                    "拔掉数据线后，CopiaGo 会尝试通过 Wi-Fi 连接。"
                };
                ("已通过 USB 连接", hint)
            }
            _ => ("iPhone 暂未连接", ""),
        }
    }

    pub fn show_guide(&self) -> bool {
        self.device.is_none() || self.pairing_complete() || self.repairing_paired()
    }

    /// A paired phone whose explicit retry stopped on the Apple service or driver. The
    /// guide holds the repair controls, while the device card and its Forget action stay
    /// available in Settings.
    pub fn repairing_paired(&self) -> bool {
        self.device.is_some()
            && self.phase == ConnectionPhase::RetryRequired
            && self.driver != DriverState::Ready
    }

    pub fn default_detail(&self) -> Message {
        if let Some((stage, _)) = self.progress
            && self.phase.busy()
        {
            return Message::new(match stage {
                DdiStage::Download => "正在将 iPhone 开发组件下载到电脑…",
                DdiStage::Sign => "正在请求 Apple 签名…",
                DdiStage::Install => "正在将开发者镜像安装到 iPhone…",
            });
        }
        Message::new(match self.phase {
            ConnectionPhase::Setup => "连接并信任你的 iPhone",
            ConnectionPhase::Pairing | ConnectionPhase::Connecting => "正在连接 iPhone…",
            ConnectionPhase::Connected { wireless: true } => "已连接（无线）",
            ConnectionPhase::Connected { wireless: false } => "已通过 USB 连接",
            ConnectionPhase::DeveloperMode => {
                "需要开启开发者模式：在 iPhone「设置 → 隐私与安全性 → 开发者模式」中开启并重启手机，解锁后点「继续连接」"
            }
            ConnectionPhase::RetryRequired => {
                "连接未完成：请保持 iPhone 解锁并连着数据线，然后点「继续连接」"
            }
            ConnectionPhase::Waiting | ConnectionPhase::Error => "未连接",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneView {
    pub key: i64,
    pub title: String,
    pub detail: String,
    pub online: bool,
    pub file_busy: bool,
}

impl PhoneView {
    pub(crate) fn can_receive_file(&self) -> bool {
        self.online && !self.file_busy
    }
}

/// State lasting across popup hides and scene rebuilds.
pub struct SettingsState {
    profile: Option<PathBuf>,
    pub phones: Vec<PhoneView>,
    pub managing: Option<i64>,
    pub settings_origin: SettingsOrigin,
    pub shortcut_id: copiago_core::shortcut::ShortcutId,
    /// Only a successful check in this session supplies an online version.
    pub shortcut_offer: Option<([u32; 3], [u32; 3])>,
    data_dir: PathBuf,
    settings: Settings,
    version: String,
    update: Option<UpdateState>,
    connection: ConnectionState,
    startup: StartupState,
    explorer_menu: Option<bool>,
    retry_hint: Option<Message>,
    diagnosis: Option<Message>,
    repair_error: Option<Message>,
    notice: Option<Message>,
    forget_until: Option<Instant>,
    forgetting: bool,
    after_driver: Option<SettingsAction>,
    shortcut_setup: bool,
    folder_help: bool,
}

impl SettingsState {
    /// Load from the directory already resolved by the application.
    pub fn load(data_dir: impl Into<PathBuf>, version: impl Into<String>) -> Self {
        let data_dir = data_dir.into();
        Self {
            profile: None,
            phones: vec![],
            managing: None,
            settings_origin: SettingsOrigin::Tray,
            shortcut_id: copiago_core::shortcut::ShortcutId::BUILTIN,
            shortcut_offer: None,
            settings: Settings::load(&data_dir),
            data_dir,
            version: version.into(),
            update: None,
            connection: ConnectionState::default(),
            startup: StartupState::default(),
            explorer_menu: None,
            retry_hint: None,
            diagnosis: None,
            repair_error: None,
            notice: None,
            forget_until: None,
            forgetting: false,
            after_driver: None,
            shortcut_setup: false,
            folder_help: false,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn bind_profile(&mut self, profile: PathBuf) {
        self.profile = Some(profile);
        self.reload();
    }

    /// Called for the sending profile, including when another phone is selected.
    pub fn observe_shortcut(&mut self, revision: Option<[u32; 3]>) {
        if self.settings.unified_file_shortcut
            && self.settings.shortcut_revision != revision
            && !self.forgetting
        {
            self.save(SettingsChange::ShortcutRevision(revision));
        }
    }

    fn load_shortcut(&mut self) {
        if let Some(profile) = &self.profile {
            let device = Settings::load(profile);
            self.settings.save_photos = device.save_photos;
            self.settings.save_synced_photos = device.save_synced_photos;
            self.settings.shortcut_revision = device.shortcut_revision;
            self.settings.file_shortcut = device.file_shortcut;
            self.settings.unified_file_shortcut = device.unified_file_shortcut;
        }
    }

    /// Re-read after a history-page action or another host-owned settings write.
    pub fn reload(&mut self) {
        self.settings = Settings::load(&self.data_dir);
        self.load_shortcut();
        if !self.settings.update_check {
            self.update = None;
        }
    }

    pub fn language(&self) -> Language {
        self.settings.language.resolve()
    }

    pub fn forgetting(&self) -> bool {
        self.forgetting
    }

    pub fn connection(&self) -> &ConnectionState {
        &self.connection
    }

    pub fn set_connection(&mut self, connection: ConnectionState) {
        if self.connection.device != connection.device {
            self.cancel_confirmation();
            self.retry_hint = None;
        }
        match connection.phase {
            ConnectionPhase::Waiting if connection.device.is_some() => {
                self.retry_hint = Some(
                    connection
                        .detail
                        .clone()
                        .unwrap_or_else(|| message!("等待 iPhone 连接")),
                );
            }
            ConnectionPhase::Connecting
                if connection.device.is_some() && connection.progress.is_none() =>
            {
                if matches!(self.connection.phase, ConnectionPhase::Connected { .. })
                    && self.connection.device == connection.device
                {
                    self.retry_hint = Some(message!("iPhone 已断开，正在自动重连"));
                }
            }
            _ => self.retry_hint = None,
        }
        if matches!(connection.phase, ConnectionPhase::Connected { .. }) {
            self.diagnosis = None;
            self.repair_error = None;
        }
        self.connection = connection;
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn available_version(&self) -> Option<&str> {
        self.update.as_ref().map(|update| update.version.as_str())
    }

    pub fn update(&self) -> Option<&UpdateState> {
        self.update.as_ref()
    }

    pub fn set_update(&mut self, update: Option<UpdateState>) {
        // A result from a cancelled check must not bring the update card back.
        self.update = update.filter(|_| self.settings.update_check);
    }

    pub fn notice(&self) -> Option<&Message> {
        self.notice.as_ref()
    }

    pub fn retry_hint(&self) -> Option<&Message> {
        self.retry_hint.as_ref()
    }

    /// Waiting for the next attempt and dialing again are one recovery in the UI.
    pub fn connection_status(&self) -> Status {
        match self.connection.phase {
            ConnectionPhase::Connected { .. } => Status::Connected,
            ConnectionPhase::Waiting | ConnectionPhase::Connecting if self.retry_hint.is_some() => {
                Status::Reconnecting
            }
            ConnectionPhase::Setup if self.connection.device.is_none() => Status::Disconnected,
            ConnectionPhase::Waiting
            | ConnectionPhase::DeveloperMode
            | ConnectionPhase::RetryRequired
            | ConnectionPhase::Error => Status::Disconnected,
            _ => Status::Connecting,
        }
    }

    pub fn diagnosis(&self) -> Option<&Message> {
        self.diagnosis.as_ref()
    }

    pub fn set_diagnosis(&mut self, notice: Option<Message>) {
        if self.diagnosis != notice {
            self.repair_error = None;
        }
        self.diagnosis = notice;
    }

    pub fn repair_error(&self) -> Option<&Message> {
        self.repair_error.as_ref()
    }

    pub fn set_notice(&mut self, notice: Option<Message>) {
        self.notice = notice;
    }

    /// Consume the connection action requested with this job. Forgetting a phone revokes it.
    pub fn complete_driver(
        &mut self,
        driver: DriverState,
        notice: Message,
    ) -> Option<SettingsAction> {
        self.connection.driver = driver;
        self.notice = None;
        if driver == DriverState::Ready {
            self.diagnosis = None;
            self.repair_error = None;
            self.notice = Some(notice);
        } else {
            self.repair_error = Some(notice);
        }
        self.after_driver
            .take()
            .filter(|action| driver == DriverState::Ready && self.can_activate(*action))
    }

    /// This per-user switch belongs to the executable, independent of the selected phone.
    pub fn set_explorer_menu(&mut self, enabled: Option<bool>) {
        self.explorer_menu = enabled;
    }

    pub fn startup(&self) -> StartupState {
        self.startup
    }

    pub fn set_startup(&mut self, state: StartupState) {
        self.startup = state;
    }

    /// After a failed write, the host can supply the registry state it read
    /// back. Passing the attempted error preserves the last known value.
    pub fn complete_startup(&mut self, result: io::Result<StartupState>) {
        match result {
            Ok(state) => self.startup = state,
            Err(_) => self.notice = Some(message!("无法更改开机启动")),
        }
    }

    /// Remove the device card only after the device worker confirms deletion.
    /// The host opens the pairing guide on success.
    pub fn complete_forget(&mut self, success: bool) {
        if !std::mem::take(&mut self.forgetting) {
            return;
        }
        self.cancel_confirmation();
        if success {
            self.after_driver = None;
            self.retry_hint = None;
            self.diagnosis = None;
            self.repair_error = None;
            self.connection = ConnectionState {
                detail: Some(message!("已忘记 iPhone。请用数据线连接后重新配对")),
                driver: self.connection.driver,
                ..ConnectionState::default()
            };
            self.notice = None;
        } else {
            self.notice = Some(message!("无法删除配对记录"));
        }
    }

    pub fn switch(&self, setting: SettingSwitch) -> (bool, bool) {
        let checked = match setting {
            SettingSwitch::SavePhotos => {
                return (
                    self.settings.save_photos,
                    self.settings.unified_file_shortcut,
                );
            }
            SettingSwitch::SaveSyncedPhotos => {
                return (self.settings.save_synced_photos, self.settings.save_photos);
            }
            SettingSwitch::FileShortcut => self.settings.file_shortcut,
            SettingSwitch::ZipSingleFile => self.settings.zip_single_file,
            SettingSwitch::Pull => self.settings.pull,
            SettingSwitch::Push => self.settings.push,
            SettingSwitch::Relay => self.settings.relay,
            SettingSwitch::PushImageFiles => self.settings.push_image_files,
            SettingSwitch::PushMarked => self.settings.push_marked,
            SettingSwitch::History => self.settings.history,
            SettingSwitch::PcHistory => self.settings.pc_history,
            SettingSwitch::AllHistory => self.settings.history || self.settings.pc_history,
            SettingSwitch::ExplorerMenu => {
                return (
                    self.explorer_menu.unwrap_or(false),
                    self.explorer_menu.is_some(),
                );
            }
            SettingSwitch::Startup => {
                return match self.startup {
                    StartupState::Unavailable => (false, false),
                    StartupState::Available { enabled } => (enabled, true),
                };
            }
            SettingSwitch::Notifications => self.settings.notifications,
            SettingSwitch::UpdateCheck => self.settings.update_check,
        };
        (checked, true)
    }

    /// The shortcut action a file-mode choice stands for, if it changes anything.
    /// Automatic save opens the shortcut setup first; it is enabled only after
    /// the user confirms the shortcut was added.
    pub fn file_mode_action(&self, automatic: bool) -> Option<SettingsAction> {
        match (automatic, self.settings.file_shortcut, self.shortcut_setup) {
            (true, false, false) | (false, true, _) => {
                Some(SettingsAction::Toggle(SettingSwitch::FileShortcut))
            }
            (false, false, true) => Some(SettingsAction::CancelFileShortcut),
            _ => None,
        }
    }

    pub fn confirmation_deadline(&self) -> Option<Instant> {
        self.forget_until
    }

    pub fn confirming_forget(&self, now: Instant) -> bool {
        self.forget_until.is_some_and(|until| now < until)
    }

    /// Call from the one-shot timer for the displayed confirmation.
    pub fn expire_confirmation(&mut self, now: Instant) -> bool {
        let expired = self.forget_until.is_some_and(|until| now >= until);
        if expired {
            self.cancel_confirmation();
        }
        expired
    }

    /// Call when hiding the popup or navigating away without a page action.
    pub fn cancel_confirmation(&mut self) {
        self.shortcut_setup = false;
        self.folder_help = false;
        self.forget_until = None;
    }

    pub fn can_activate(&self, action: SettingsAction) -> bool {
        match action {
            SettingsAction::ToggleFolderHelp => self.settings.file_shortcut && !self.shortcut_setup,
            SettingsAction::Toggle(SettingSwitch::ExplorerMenu) => self.explorer_menu.is_some(),
            SettingsAction::Toggle(
                setting @ (SettingSwitch::SavePhotos | SettingSwitch::SaveSyncedPhotos),
            ) => !self.forgetting && self.switch(setting).1,
            SettingsAction::Toggle(SettingSwitch::Startup) => {
                matches!(self.startup, StartupState::Available { .. })
            }
            SettingsAction::TemporaryReceipts
            | SettingsAction::ChangeReceiveFolder
            | SettingsAction::OpenReceiveFolder => self.settings.receive_folder.is_some(),
            SettingsAction::ChooseReceiveFolder => self.settings.receive_folder.is_none(),
            SettingsAction::ChooseLanguage(preference) => preference != self.settings.language,
            SettingsAction::ChooseFileAskMb(value) => {
                FILE_ASK_MB_CHOICES.contains(&value) && value != self.settings.file_ask_mb
            }
            SettingsAction::ToggleType(direction, kind) => {
                let selected = direction.selected(&self.settings);
                direction.choices().contains(&kind)
                    && (selected.len() > 1 || !selected.contains(&kind))
            }
            SettingsAction::RequestPair => {
                !self.forgetting
                    && self.connection.driver != DriverState::Installing
                    && self.connection.device.is_none()
                    && !self.connection.phase.busy()
                    && !self.connection.phase.can_continue()
            }
            SettingsAction::Retry => {
                !self.forgetting
                    && self.connection.driver != DriverState::Installing
                    && (self.connection.can_retry()
                        || self.connection_status() == Status::Reconnecting)
            }
            SettingsAction::ForgetDevice => self.connection.device.is_some() && !self.forgetting,
            SettingsAction::InstallDriver => {
                !self.forgetting
                    && !self.connection.phase.busy()
                    && matches!(
                        self.connection.driver,
                        DriverState::Missing
                            | DriverState::AppleDevicesApp
                            | DriverState::ServiceUnavailable
                            | DriverState::UsbDriver
                            | DriverState::Failed
                    )
            }
            SettingsAction::OpenAppleDevicesStore => matches!(
                self.connection.driver,
                DriverState::Missing
                    | DriverState::Failed
                    | DriverState::ServiceUnavailable
                    | DriverState::UsbDriver
            ),
            SettingsAction::OpenPcHistory | SettingsAction::ShareFiles => self.offer_pc_history(),
            SettingsAction::OpenPairingGuide => self.unpaired(),
            SettingsAction::FinishPairing => self.connection.pairing_complete(),
            SettingsAction::OpenUpdate => self.update.is_some(),
            SettingsAction::DownloadUpdate
            | SettingsAction::CancelUpdate
            | SettingsAction::InstallUpdate
            | SettingsAction::ConfirmInstall
            | SettingsAction::RevealUpdate
            | SettingsAction::QuitForUpdate => self
                .update
                .as_ref()
                .is_some_and(|update| update_allows(update, action)),
            _ => true,
        }
    }

    /// Apply an action on the UI thread. A failed write leaves the previous
    /// settings effective and sets a localized notice for the next render.
    pub fn activate(&mut self, action: SettingsAction, now: Instant) -> Option<SettingsEffect> {
        if let SettingsAction::FileMode(automatic) = action {
            return self
                .file_mode_action(automatic)
                .and_then(|action| self.activate(action, now));
        }
        if !self.can_activate(action) {
            return None;
        }
        self.notice = None;
        Some(match action {
            SettingsAction::Toggle(SettingSwitch::Startup) => {
                SettingsEffect::SetStartupEnabled(!self.switch(SettingSwitch::Startup).0)
            }
            SettingsAction::Toggle(SettingSwitch::ExplorerMenu) => {
                SettingsEffect::SetExplorerMenu(!self.explorer_menu?)
            }
            SettingsAction::ToggleFolderHelp => {
                self.folder_help = !self.folder_help;
                return None;
            }
            SettingsAction::ShowFileShortcut => {
                self.folder_help = false;
                self.shortcut_setup = true;
                return None;
            }
            SettingsAction::CancelFileShortcut => {
                self.shortcut_setup = false;
                return None;
            }
            // Resolved into a shortcut action before this match.
            SettingsAction::FileMode(_)
            | SettingsAction::AddPhone
            | SettingsAction::ManagePhone(_) => return None,
            SettingsAction::ConfirmFileShortcut | SettingsAction::ConfirmUnifiedShortcut => {
                let unified = action == SettingsAction::ConfirmUnifiedShortcut;
                // Closing the guide for the current protocol must not retire a
                // running transfer or discard a batch's individual retry buttons.
                if self.settings.file_shortcut && self.settings.unified_file_shortcut == unified {
                    self.shortcut_setup = false;
                    return None;
                }
                let effect = self.save(if unified {
                    SettingsChange::ConfirmUnifiedShortcut
                } else {
                    SettingsChange::FileShortcut(true)
                });
                if effect.is_some() {
                    self.shortcut_setup = false;
                }
                return effect;
            }
            SettingsAction::Toggle(SettingSwitch::FileShortcut) if !self.settings.file_shortcut => {
                // Launching Shortcuts cannot tell whether the named workflow exists.
                self.shortcut_setup = true;
                return None;
            }
            SettingsAction::Toggle(setting) => {
                let value = !self.switch(setting).0;
                let change = match setting {
                    SettingSwitch::FileShortcut => {
                        self.shortcut_setup = false;
                        self.folder_help = false;
                        SettingsChange::FileShortcut(false)
                    }
                    SettingSwitch::SavePhotos => SettingsChange::SavePhotos(value),
                    SettingSwitch::SaveSyncedPhotos => SettingsChange::SaveSyncedPhotos(value),
                    SettingSwitch::ZipSingleFile => SettingsChange::ZipSingleFile(value),
                    SettingSwitch::Pull => SettingsChange::Pull(value),
                    SettingSwitch::Push => SettingsChange::Push(value),
                    SettingSwitch::Relay => SettingsChange::Relay(value),
                    SettingSwitch::PushImageFiles => SettingsChange::PushImageFiles(value),
                    SettingSwitch::PushMarked => SettingsChange::PushMarked(value),
                    SettingSwitch::History => SettingsChange::History(value),
                    SettingSwitch::PcHistory => SettingsChange::PcHistory(value),
                    SettingSwitch::AllHistory => SettingsChange::AllHistory(value),
                    SettingSwitch::Notifications => SettingsChange::Notifications(value),
                    SettingSwitch::UpdateCheck => SettingsChange::UpdateCheck(value),
                    SettingSwitch::Startup | SettingSwitch::ExplorerMenu => {
                        unreachable!("registry switches are handled by the host")
                    }
                };
                return self.save(change);
            }
            SettingsAction::ChooseTheme(value) => {
                // Keep the selected theme in the tab order across a palette rebuild.
                if value == self.settings.theme {
                    return None;
                }
                return self.save(SettingsChange::Theme(value));
            }
            SettingsAction::ChooseLanguage(value) => {
                return self.save(SettingsChange::Language(value));
            }
            SettingsAction::TemporaryReceipts => {
                return self.save(SettingsChange::ReceiveFolder(None));
            }
            SettingsAction::ChooseReceiveFolder | SettingsAction::ChangeReceiveFolder => {
                SettingsEffect::ChooseReceiveFolder
            }
            SettingsAction::OpenReceiveFolder => SettingsEffect::OpenReceiveFolder,
            SettingsAction::ChooseFileAskMb(value) => {
                return self.save(SettingsChange::FileAskMb(value));
            }
            SettingsAction::ToggleType(direction, kind) => {
                let current = direction.selected(&self.settings);
                let types = direction
                    .choices()
                    .iter()
                    .copied()
                    .filter(|value| current.contains(value) != (*value == kind))
                    .collect();
                return self.save(match direction {
                    SyncDirection::ToPc => SettingsChange::PullTypes(types),
                    SyncDirection::ToPhone => SettingsChange::PushTypes(types),
                });
            }
            SettingsAction::RequestPair => {
                self.start_connection(ConnectionPhase::Pairing);
                SettingsEffect::RequestPair
            }
            SettingsAction::Retry => {
                self.start_connection(ConnectionPhase::Connecting);
                SettingsEffect::Retry
            }
            SettingsAction::ForgetDevice => {
                if self.confirming_forget(now) {
                    self.cancel_confirmation();
                    self.forgetting = true;
                    SettingsEffect::ForgetDevice
                } else {
                    self.forget_until = now.checked_add(FORGET_WINDOW);
                    return None;
                }
            }
            SettingsAction::InstallDriver => {
                self.repair_error = None;
                self.after_driver = Some(
                    if self.connection.device.is_some() || self.connection.phase.can_continue() {
                        SettingsAction::Retry
                    } else {
                        SettingsAction::RequestPair
                    },
                );
                let notice = match self.connection.driver {
                    DriverState::ServiceUnavailable => {
                        message!("正在修复 Apple 连接服务，请完成 Windows 管理员授权。")
                    }
                    DriverState::UsbDriver => {
                        message!("正在修复 Apple USB 驱动，请完成 Windows 管理员授权。")
                    }
                    DriverState::AppleDevicesApp => message!("正在打开 Apple Devices…"),
                    _ => message!("正在安装 Apple 连接组件，请完成 Windows 提示。"),
                };
                self.connection.driver = DriverState::Installing;
                self.notice = Some(notice);
                SettingsEffect::InstallDriver
            }
            SettingsAction::OpenAppleDevicesStore => SettingsEffect::OpenAppleDevicesStore,
            SettingsAction::FinishPairing => {
                self.connection.first_connection = false;
                self.cancel_confirmation();
                SettingsEffect::ShowHistory
            }
            SettingsAction::OpenUpdate => SettingsEffect::OpenUpdate,
            SettingsAction::DownloadUpdate => SettingsEffect::DownloadUpdate,
            SettingsAction::CancelUpdate => SettingsEffect::CancelUpdate,
            SettingsAction::InstallUpdate => SettingsEffect::InstallUpdate,
            SettingsAction::ConfirmInstall => SettingsEffect::ConfirmInstall,
            SettingsAction::RevealUpdate => SettingsEffect::RevealUpdate,
            SettingsAction::QuitForUpdate => SettingsEffect::QuitForUpdate,
            SettingsAction::CopyDiagnostics => SettingsEffect::CopyDiagnostics,
            SettingsAction::ReportIssue => SettingsEffect::ReportIssue,
            SettingsAction::OpenSettings => {
                self.cancel_confirmation();
                SettingsEffect::ShowSettings
            }
            SettingsAction::OpenPcHistory => SettingsEffect::ShowPcHistory,
            SettingsAction::ShareFiles => SettingsEffect::ChooseShareFiles,
            SettingsAction::OpenPairingGuide => SettingsEffect::ShowPairingGuide,
            SettingsAction::Back => {
                self.cancel_confirmation();
                self.settings_back()
            }
            SettingsAction::Close => {
                self.cancel_confirmation();
                SettingsEffect::Close
            }
        })
    }

    fn start_connection(&mut self, phase: ConnectionPhase) {
        self.diagnosis = None;
        self.repair_error = None;
        self.connection.phase = phase;
        self.connection.detail = None;
        self.connection.progress = None;
    }

    /// Called only after the picker worker has checked the selected directory.
    pub fn complete_receive_folder(&mut self, folder: PathBuf) -> Option<SettingsEffect> {
        self.save(SettingsChange::ReceiveFolder(Some(folder)))
    }

    fn save(&mut self, change: SettingsChange) -> Option<SettingsEffect> {
        let per_phone = matches!(
            change,
            SettingsChange::FileShortcut(_)
                | SettingsChange::ConfirmUnifiedShortcut
                | SettingsChange::ShortcutRevision(_)
                | SettingsChange::SavePhotos(_)
                | SettingsChange::SaveSyncedPhotos(_)
        ) && self.profile.is_some();
        let dir = if per_phone {
            self.profile.as_ref().unwrap()
        } else {
            &self.data_dir
        };
        match Settings::update(dir, change.clone()) {
            Ok(settings) => {
                if per_phone {
                    self.settings.save_photos = settings.save_photos;
                    self.settings.save_synced_photos = settings.save_synced_photos;
                    self.settings.shortcut_revision = settings.shortcut_revision;
                    self.settings.file_shortcut = settings.file_shortcut;
                    self.settings.unified_file_shortcut = settings.unified_file_shortcut;
                } else {
                    self.settings = settings;
                    self.load_shortcut();
                }
                if !self.settings.update_check {
                    self.update = None;
                }
                Some(SettingsEffect::SettingChanged(change))
            }
            Err(_) => {
                self.notice = Some(Message::new(match change {
                    SettingsChange::ReceiveFolder(_) => "无法保存接收文件夹设置，仍使用原设置",
                    SettingsChange::Theme(_) => "无法保存主题设置",
                    SettingsChange::Language(_) => "无法保存语言设置",
                    SettingsChange::History(_)
                    | SettingsChange::PcHistory(_)
                    | SettingsChange::AllHistory(_) => "无法保存历史设置",
                    SettingsChange::Notifications(_) => "无法保存通知设置",
                    SettingsChange::UpdateCheck(_) => "无法保存更新设置",
                    _ => "无法保存同步设置",
                }));
                None
            }
        }
    }
}

/// The update card offers each action only in the stages where it does something.
fn update_allows(update: &UpdateState, action: SettingsAction) -> bool {
    match (&update.stage, action) {
        (UpdateStage::Available | UpdateStage::Failed(_), SettingsAction::DownloadUpdate) => {
            update.package != UpdatePackage::Page
        }
        (
            UpdateStage::Downloading { .. } | UpdateStage::Confirming,
            SettingsAction::CancelUpdate,
        )
        | (UpdateStage::Ready, SettingsAction::InstallUpdate)
        | (UpdateStage::Confirming, SettingsAction::ConfirmInstall)
        | (
            UpdateStage::Saved { .. },
            SettingsAction::RevealUpdate | SettingsAction::QuitForUpdate,
        ) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
