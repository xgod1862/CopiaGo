use std::time::{Duration, Instant};

use copiago_core::{diagnostic, history::Source, i18n::message, settings::SettingsChange};
use copiago_device::DeviceCommand;
use copiago_ui::{
    history::{FileHint, FileHintAction, HistoryAction, HistoryRowId, StatusTone},
    settings_page::{ConnectionState, DriverState, SettingSwitch, SettingsAction, SettingsEffect},
};
use copiago_win::startup;

use super::{Host, Screen, driver, images::Operation, popup::Target, sync::HistoryCopy};

const COPY_HIDE_DELAY: Duration = Duration::from_millis(450);

fn hide_after_copy(action: HistoryAction, previewing: bool) -> bool {
    matches!(action, HistoryAction::Copy(_)) && !previewing
}

impl Host<'_> {
    pub(super) fn activate_target(&mut self, target: Target, now: Instant) {
        match target {
            Target::History(target) => {
                let action = self.history_page.activate(target, now);
                if let Some(action) = action {
                    self.history_action(action, now);
                }
                self.redraw(now);
            }
            Target::Settings(action) => {
                // The file-mode options stand for the shortcut switch, so the
                // switch's logging and follow-up below apply to them too.
                let action = match action {
                    SettingsAction::FileMode(automatic) => {
                        match self.settings.file_mode_action(automatic) {
                            Some(action) => action,
                            None => return,
                        }
                    }
                    action => action,
                };
                if action == SettingsAction::Toggle(SettingSwitch::FileShortcut) {
                    diagnostic::event(format_args!(
                        "event=file_shortcut_requested source=settings enabled={}",
                        !self.settings.settings().file_shortcut
                    ));
                }
                self.settings_action(action, now);
            }
        }
    }

    fn history_action(&mut self, action: HistoryAction, now: Instant) {
        match action {
            HistoryAction::OpenFile(target) => self.open_file(target),
            HistoryAction::LoadText(row) => match self.history.get(row.id) {
                Ok(Some(copiago_core::history::StoredClip::Text(text))) => {
                    self.history_page.show_text(row, text);
                }
                result => {
                    let (reason, kind, os_code) = match result {
                        Ok(None) => ("missing", None, None),
                        Ok(Some(_)) => ("type_mismatch", None, None),
                        Err(err) => ("io", Some(err.kind()), err.raw_os_error()),
                    };
                    diagnostic::event(format_args!(
                        "event=history_read_failed stage=expand reason={reason} kind={kind:?} os_code={os_code:?}"
                    ));
                    self.set_status(message!("无法读取历史"), StatusTone::Warning);
                }
            },
            HistoryAction::ChooseFiles => self.choose_files(),
            HistoryAction::RetryItem(id, i) => self.retry_batch_item(id, i),
            HistoryAction::RetryFile(id) => self.retry_file(id),
            HistoryAction::FileHint(action) => {
                // The hint sits under the row that was sent, wherever the keyboard row is.
                let Some((row, _)) = self.history_page.file_hint_row() else {
                    return;
                };
                diagnostic::event(format_args!("event=file_hint action={action:?}"));
                match action {
                    FileHintAction::RetryZip => {
                        if let Some(id) = self.sender.result_for_row(row) {
                            self.retry_file(id);
                        }
                    }
                    FileHintAction::Setup => self.history_page.show_file_hint(row, FileHint::Setup),
                    FileHintAction::Help => self.history_page.show_file_hint(row, FileHint::Help),
                    FileHintAction::Dismiss => {
                        if let Some(id) = self.sender.result_for_row(row) {
                            self.dismiss_file(id);
                        } else {
                            self.history_page.clear_file_hint();
                        }
                    }
                    FileHintAction::Enable | FileHintAction::Manual => {
                        let enabled = action == FileHintAction::Enable;
                        let confirmation = SettingsAction::confirm_qr_shortcut();
                        let unified =
                            enabled && confirmation == SettingsAction::ConfirmUnifiedShortcut;
                        let matches_selection = |settings: &copiago_core::settings::Settings| {
                            settings.file_shortcut == enabled
                                && settings.unified_file_shortcut == unified
                        };
                        if !matches_selection(self.settings.settings()) {
                            self.settings_action(
                                if enabled {
                                    confirmation
                                } else {
                                    SettingsAction::Toggle(SettingSwitch::FileShortcut)
                                },
                                now,
                            );
                        }
                        if !matches_selection(self.settings.settings()) {
                            return;
                        }
                        self.history_page.clear_file_hint();
                        if enabled {
                            self.history_page.show_file_hint(row, FileHint::Enabled);
                        }
                    }
                }
            }
            HistoryAction::Copy(id) | HistoryAction::CopySelection { row: id, .. } => {
                self.copy_hide_at = None;
                self.hide_after_image = None;
                let hide = hide_after_copy(action, self.popup.preview_row().is_some());
                let copied = if let HistoryAction::CopySelection { start, end, .. } = action {
                    self.history_page
                        .selection_text(id, start, end, || {
                            match self.history.get(id.id).ok()?? {
                                copiago_core::history::StoredClip::Text(text) => Some(text),
                                _ => None,
                            }
                        })
                        .is_some_and(|text| self.write_local_text(text).is_ok())
                } else {
                    match self.copy_from_history(id) {
                        Ok(HistoryCopy::Published) => true,
                        Ok(HistoryCopy::Preparing) => {
                            self.hide_after_image = hide.then_some(id);
                            return;
                        }
                        Err(_) => false,
                    }
                };
                self.finish_history_copy(id, copied, hide, now);
            }
            HistoryAction::Send(id) => self.send_from_history(id),
            HistoryAction::RevealFile(id) => self.reveal_file(id),
            HistoryAction::Delete(id) => {
                if self.history.remove(id.id).is_err() {
                    self.set_status(message!("无法删除这条历史"), StatusTone::Warning);
                } else {
                    self.remove_file_history(Some(id));
                    self.refresh_entries();
                }
            }
            HistoryAction::Clear(source) => {
                if self.history.clear(Some(source)).is_err() {
                    self.set_status(message!("无法清空历史"), StatusTone::Warning);
                } else {
                    self.images.invalidate_history(source);
                    if source == Source::Pc {
                        self.remove_file_history(None);
                    }
                    self.refresh_entries();
                }
            }
            HistoryAction::Enable(source) => {
                let setting = match source {
                    Source::Phone => SettingSwitch::History,
                    Source::Pc => SettingSwitch::PcHistory,
                };
                if !self.settings.switch(setting).0 {
                    self.settings_action(SettingsAction::Toggle(setting), now);
                }
            }
            HistoryAction::RespondToOffer { id, accept } => self.answer_file_offer(id, accept),
            HistoryAction::CancelUpload(id) => self.cancel_upload(id),
            HistoryAction::Retry => self.settings_action(SettingsAction::Retry, now),
            HistoryAction::OpenSettings => self.navigate(Screen::Settings, now),
            // The footer link leads to the update card at the top of Settings.
            HistoryAction::OpenUpdate => self.navigate(Screen::Settings, now),
        }
    }

    pub(super) fn finish_history_copy(
        &mut self,
        id: HistoryRowId,
        copied: bool,
        hide: bool,
        now: Instant,
    ) {
        self.copy_hide_at = (copied && hide).then_some(now + COPY_HIDE_DELAY);
        if copied && hide {
            self.history_page.copied(id);
        } else if copied {
            // Repainting the row to show a checkmark would discard its selection.
            self.show_feedback(&message!("已复制"));
        } else {
            let notice = message!("无法复制这条历史");
            if !hide {
                self.show_feedback(&notice);
            }
            self.set_status(notice, StatusTone::Warning);
        }
    }

    fn settings_action(&mut self, action: SettingsAction, now: Instant) {
        if matches!(
            action,
            SettingsAction::ShowFileShortcut
                | SettingsAction::CancelFileShortcut
                | SettingsAction::ConfirmFileShortcut
                | SettingsAction::ConfirmUnifiedShortcut
        ) {
            diagnostic::event(format_args!("event=file_shortcut_setup action={action:?}"));
        }
        let connection = self.settings.connection().clone();
        let was_available = self.settings.notice().is_some();
        if let Some(effect) = self.settings.activate(action, now) {
            match effect {
                SettingsEffect::SettingChanged(change) => self.setting_changed(change, now),
                SettingsEffect::SetStartupEnabled(enabled) => {
                    let result =
                        startup::set_startup_enabled(enabled).and_then(|()| super::read_startup());
                    self.settings.complete_startup(result);
                }
                SettingsEffect::RequestPair => {
                    self.request_connection(DeviceCommand::RequestPair, connection)
                }
                SettingsEffect::Retry => self.request_connection(DeviceCommand::Retry, connection),
                SettingsEffect::ForgetDevice => self.begin_forget(),
                SettingsEffect::InstallDriver => {
                    self.install_driver(now, driver::Job::for_state(connection.driver))
                }
                SettingsEffect::OpenAppleDevicesStore => {
                    let notice = match driver::open_manual_download() {
                        Ok(driver::ManualSource::Store) => message!(
                            "已打开 Microsoft Store。请安装「Apple Devices」，装好后回到这里点「连接 iPhone」。"
                        ),
                        Ok(driver::ManualSource::AppleWebsite) => message!(
                            "已在浏览器中从 apple.com 下载 iTunes（约 200 MB，内含 Apple 设备连接组件）。安装完成后回到这里点「连接 iPhone」。"
                        ),
                        Err(_) => message!(
                            "无法打开下载页面。请在浏览器中访问 apple.com/itunes/download/win64 下载并安装 iTunes，然后回到这里点「连接 iPhone」。"
                        ),
                    };
                    diagnostic::event(format_args!("event=manual_download_opened"));
                    self.settings.set_notice(Some(notice));
                }
                SettingsEffect::ShowHistory => {
                    self.navigate(Screen::History, now);
                    return;
                }
                SettingsEffect::ShowPairingGuide => {
                    self.navigate(Screen::Guide, now);
                    return;
                }
                SettingsEffect::ShowSettings => {
                    self.navigate(Screen::Settings, now);
                    return;
                }
                SettingsEffect::OpenUpdate => self.open_update(),
                SettingsEffect::DownloadUpdate => {
                    self.updater.download(self.settings.language());
                    self.publish_update();
                }
                SettingsEffect::CancelUpdate => {
                    self.updater.cancel();
                    self.publish_update();
                }
                SettingsEffect::InstallUpdate => {
                    self.updater.request_install();
                    self.publish_update();
                }
                SettingsEffect::ConfirmInstall => {
                    self.quit = self.updater.confirm_install();
                    self.publish_update();
                }
                SettingsEffect::RevealUpdate => {
                    if let Err(notice) = self.updater.reveal() {
                        self.settings.set_notice(Some(notice));
                    }
                }
                SettingsEffect::QuitForUpdate => self.quit = true,
                SettingsEffect::CopyDiagnostics => self.copy_diagnostics(),
                SettingsEffect::ReportIssue => self.report_issue(),
                SettingsEffect::Close => {
                    self.close_popup(now);
                    return;
                }
            }
        }
        if matches!(
            action,
            SettingsAction::Toggle(SettingSwitch::FileShortcut)
                | SettingsAction::ConfirmFileShortcut
                | SettingsAction::ConfirmUnifiedShortcut
        ) && self.settings.notice().is_some()
        {
            diagnostic::event(format_args!("event=file_shortcut_set result=failed"));
        }
        if self.popup.screen() == Screen::History
            && let Some(notice) = self.settings.notice().filter(|_| !was_available).cloned()
        {
            self.set_status(notice, StatusTone::Warning);
        }
        self.redraw(now);
    }

    fn setting_changed(&mut self, change: SettingsChange, now: Instant) {
        if matches!(change, SettingsChange::Theme(_)) {
            // The normal redraw applies appearance changes without touching clipboard sync.
            return;
        }
        match &change {
            SettingsChange::History(false) => self.images.invalidate_history(Source::Phone),
            SettingsChange::PcHistory(false) => self.images.invalidate_history(Source::Pc),
            SettingsChange::Pull(_) | SettingsChange::PullTypes(_) => {
                self.images.cancel(Operation::Phone)
            }
            SettingsChange::Push(_)
            | SettingsChange::PushTypes(_)
            | SettingsChange::PushMarked(_) => self.images.cancel(Operation::ReadWindows),
            _ => {}
        }
        self.clipboard_sync.update_settings(
            self.settings.settings().clone(),
            self.clipboard.sequence_number(),
        );
        // The manual ZIP preference applies to the next selection only.
        // Never abort an automatic save or discard its receipt when it changes.
        if matches!(change, SettingsChange::ZipSingleFile(_))
            && !self.settings.settings().file_shortcut
        {
            self.sender.invalidate_picker();
        }
        if matches!(
            change,
            SettingsChange::FileShortcut(_) | SettingsChange::ConfirmUnifiedShortcut
        ) {
            self.history_page.clear_file_hint();
            self.sender.invalidate_picker();
            if !self.stop_receipt_wait() {
                let cancelled = self.sender.cancel_before_write();
                if self.sender.upload_status().is_some() {
                    let notice = if cancelled {
                        message!("发送方式已变化，已取消发送")
                    } else {
                        message!("文件已提交发送，无法撤回，请在 iPhone 上确认")
                    };
                    self.set_status(notice, StatusTone::Muted);
                }
                if !cancelled && let Some(row) = self.sender.detach_source() {
                    self.history_page.cancel_send(row);
                }
                if cancelled && let Some(row) = self.sender.cancel("mode_changed") {
                    self.history_page.cancel_send(row);
                }
            }
        }
        match change {
            SettingsChange::ZipSingleFile(enabled) => {
                diagnostic::event(format_args!("event=zip_single_file_set enabled={enabled}"));
            }
            SettingsChange::FileShortcut(enabled) => {
                diagnostic::event(format_args!("event=file_shortcut_set enabled={enabled}"));
                self.sender.first = enabled;
            }
            SettingsChange::ConfirmUnifiedShortcut => {
                diagnostic::event(format_args!(
                    "event=file_shortcut_set enabled=true protocol=2"
                ));
                self.sender.first = false;
            }
            SettingsChange::Language(_) => {
                let language = self.settings.language();
                self.history_page.set_language(language);
                self.tray.set_menu_labels(super::menu_labels(language));
            }
            SettingsChange::History(_) | SettingsChange::PcHistory(_) => {
                diagnostic::event(format_args!(
                    "event=history_settings pc_history={} phone_history={}",
                    self.settings.settings().pc_history,
                    self.settings.settings().history
                ));
                self.refresh_entries();
            }
            SettingsChange::Notifications(enabled) => self.tray.set_notifications_enabled(enabled),
            SettingsChange::UpdateCheck(enabled) => {
                self.updater.set_enabled(enabled);
                self.publish_update();
                self.redraw(now);
            }
            _ => {}
        }
    }

    fn request_connection(&mut self, command: DeviceCommand, previous: ConnectionState) {
        // Saved RemotePairing records can connect over Wi-Fi without the USB
        // service. Only gate a fresh USB pairing on the local service check.
        if previous.device.is_none() && !copiago_device::has_pairing_records(&self.data_dir) {
            let check = driver::diagnose(false);
            if check.state != DriverState::Ready {
                let mut connection = previous;
                connection.driver = check.state;
                self.settings.set_connection(connection);
                // Explain the cause and the repair button, but never raise an
                // administrator prompt the user did not ask for: "Connect" is not
                // consent to change a system service.
                self.settings.set_diagnosis(check.notice);
                return;
            }
        }
        if self.worker.commands.try_send(command).is_ok() {
            // A user-started attempt deserves a fresh Apple service check.
            self.connection.refresh_service_check();
            let connection = self.settings.connection();
            self.set_status(connection.default_detail(), StatusTone::Muted);
            diagnostic::event(format_args!(
                "event=connection_requested phase={:?}",
                self.settings.connection().phase
            ));
        } else {
            self.settings.set_connection(previous);
            self.settings
                .set_notice(Some(message!("同步进程已停止，请重新打开应用")));
        }
    }

    fn begin_forget(&mut self) {
        self.images.cancel_session();
        self.history_page.clear_file_hint();
        self.sender.invalidate_picker();
        if !self.stop_receipt_wait()
            && let Some(row) = self.sender.cancel("forget")
        {
            self.history_page.send_failed(row);
        }
        if self
            .worker
            .commands
            .try_send(DeviceCommand::Forget)
            .is_err()
        {
            self.settings.complete_forget(false);
            self.set_status(message!("无法删除配对记录"), StatusTone::Warning);
        } else {
            self.clipboard_sync.connected(false);
        }
    }

    pub(super) fn finish_forget(&mut self, success: bool, now: Instant) {
        if !self.settings.forgetting() {
            return;
        }
        self.settings.complete_forget(success);
        diagnostic::event(format_args!("event=forget success={success}"));
        super::sync::retire_forgotten_session(
            &mut self.clipboard_sync,
            &mut self.offer,
            &mut self.pushes,
            success,
        );
        // Push results of the retired session are ignored, so none will end the mark.
        self.history_page.cancel_sending();
        if success {
            if self.settings.settings().file_shortcut {
                self.settings_action(SettingsAction::Toggle(SettingSwitch::FileShortcut), now);
            }
            self.reset_connection_feedback();
            let mut connection = self.settings.connection().clone();
            if self.driver_install.is_none() {
                connection.driver = driver::detect();
            }
            self.settings.set_connection(connection);
            self.set_status(
                message!("已忘记 iPhone。请用数据线连接后重新配对"),
                StatusTone::Muted,
            );
            self.navigate(Screen::Guide, now);
        } else {
            let message = message!("无法删除配对记录");
            self.set_status(message, StatusTone::Warning);
        }
    }

    fn install_driver(&mut self, now: Instant, job: driver::Job) {
        // Opening Apple Devices changes nothing on the system, so isolated test instances
        // may do it too.
        let blocked = self.isolated && job != driver::Job::OpenAppleDevices;
        let install = if blocked {
            Err(std::io::ErrorKind::PermissionDenied.into())
        } else {
            driver::DriverInstall::start(now, job)
        };
        match install {
            Ok(install) => self.driver_install = Some(install),
            Err(_) => {
                let (state, message) = if blocked {
                    // An isolated test instance must never change system components; the
                    // generic "restart your PC" advice would send testers the wrong way.
                    (
                        match job {
                            driver::Job::RepairDriver => DriverState::UsbDriver,
                            driver::Job::RepairService => DriverState::ServiceUnavailable,
                            driver::Job::Install => DriverState::Missing,
                            driver::Job::OpenAppleDevices => DriverState::AppleDevicesApp,
                        },
                        message!(
                            "这是隔离测试实例（设置了 ICB_INSTANCE_NAMESPACE），不会安装或修复 Apple 组件。请用正常启动的 CopiaGo 操作。"
                        ),
                    )
                } else if job == driver::Job::OpenAppleDevices {
                    (
                        DriverState::AppleDevicesApp,
                        message!(
                            "无法自动打开 Apple Devices。请从开始菜单打开「Apple Devices」，然后回到这里点「连接 iPhone」。"
                        ),
                    )
                } else if job != driver::Job::Install {
                    (
                        if job == driver::Job::RepairDriver {
                            DriverState::UsbDriver
                        } else {
                            DriverState::ServiceUnavailable
                        },
                        message!(
                            "无法启动修复。请重启电脑后再试；仍不行请点「手动下载安装」重新安装 Apple 组件。"
                        ),
                    )
                } else {
                    driver::failed_to_run()
                };
                self.set_driver_result(state, message);
            }
        }
    }

    pub(super) fn set_driver_result(
        &mut self,
        state: DriverState,
        notice: copiago_core::i18n::Message,
    ) {
        self.connection.refresh_service_check();
        if let Some(action) = self.settings.complete_driver(state, notice) {
            let previous = self.settings.connection().clone();
            let command = match self.settings.activate(action, Instant::now()) {
                Some(SettingsEffect::Retry) => Some(DeviceCommand::Retry),
                Some(SettingsEffect::RequestPair) => Some(DeviceCommand::RequestPair),
                _ => None,
            };
            if let Some(command) = command {
                self.request_connection(command, previous);
            }
        }
    }

    fn open_update(&mut self) {
        if self.updater.open_page().is_err() {
            let warning = message!("无法打开浏览器");
            self.settings.set_notice(Some(warning.clone()));
            self.set_status(warning, StatusTone::Warning);
        }
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use copiago_ui::history::HistoryRowId;

    #[test]
    fn only_copying_a_whole_history_row_hides_the_panel() {
        for source in [Source::Pc, Source::Phone] {
            let row = HistoryRowId { source, id: 1 };
            assert!(hide_after_copy(HistoryAction::Copy(row), false));
            assert!(!hide_after_copy(HistoryAction::Copy(row), true));
            assert!(!hide_after_copy(
                HistoryAction::CopySelection {
                    row,
                    start: 0,
                    end: 2
                },
                false
            ));
        }
    }
}
