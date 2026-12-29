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
                if !self.history_page.picking() {
                    self.pending_send = None;
                }
                self.redraw(now);
            }
            Target::Settings(SettingsAction::AddPhone) => self.add_phone(now),
            Target::Settings(SettingsAction::ManagePhone(key)) => self.manage_phone(key, now),
            Target::Settings(action) => {
                // The file-mode options stand for the shortcut switch, so the
                // switch's logging and follow-up below apply to them too.
                let action = match action {
                    SettingsAction::FileMode(automatic) => {
                        match self.phone.settings.file_mode_action(automatic) {
                            Some(action) => action,
                            None => return,
                        }
                    }
                    action => action,
                };
                if action == SettingsAction::Toggle(SettingSwitch::FileShortcut) {
                    diagnostic::event(format_args!(
                        "event=file_shortcut_requested source=settings enabled={}",
                        !self.phone.settings.settings().file_shortcut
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
            HistoryAction::ChooseFiles => self.choose_files(None),
            HistoryAction::ReselectFiles(task, _) => self.choose_files(Some(task)),
            HistoryAction::ConfirmRecipients => self.confirm_recipients(),
            HistoryAction::RetryItem(id, i) => {
                self.with_task(id, |h| h.retry_batch_item(id, i, false))
            }
            HistoryAction::RetryAsFile(id, i) => {
                self.with_task(id, |h| h.retry_batch_item(id, i, true))
            }
            HistoryAction::RetryFile(id) => self.with_task(id, |h| h.retry_file(id)),
            HistoryAction::FileHint(action) => {
                // The hint sits under the row that was sent, wherever the keyboard row is.
                let Some((row, _)) = self.history_page.file_hint_row() else {
                    return;
                };
                diagnostic::event(format_args!("event=file_hint action={action:?}"));
                match action {
                    FileHintAction::RetryZip => {
                        if let Some(id) = self.phone.sender.result_for_row(row) {
                            self.retry_file(id);
                        }
                    }
                    FileHintAction::Setup => self.history_page.show_file_hint(row, FileHint::Setup),
                    FileHintAction::Help => self.history_page.show_file_hint(row, FileHint::Help),
                    FileHintAction::Dismiss => {
                        if let Some(id) = self.phone.sender.result_for_row(row) {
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
                        if !matches_selection(self.phone.settings.settings()) {
                            self.settings_action(
                                if enabled {
                                    confirmation
                                } else {
                                    SettingsAction::Toggle(SettingSwitch::FileShortcut)
                                },
                                now,
                            );
                        }
                        if !matches_selection(self.phone.settings.settings()) {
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
                let selection = match action {
                    HistoryAction::CopySelection { start, end, .. } => Some((start, end)),
                    _ => None,
                };
                let copied = match self.copy_from_history(id, selection) {
                    Ok(HistoryCopy::Published) => true,
                    Ok(HistoryCopy::Preparing) => {
                        self.hide_after_image = hide.then_some(id);
                        return;
                    }
                    Err(_) => false,
                };
                self.finish_history_copy(id, copied, hide, now);
            }
            HistoryAction::ImageGroup(id, action) => self.use_image_group(id, action),
            HistoryAction::Send(id) => self.send_from_history(id),
            HistoryAction::RevealFile(id) => self.reveal_file(id),
            HistoryAction::Delete(id) => {
                if self.history.remove(id.id).is_err() {
                    self.set_status(message!("无法删除这条历史"), StatusTone::Warning);
                } else {
                    self.remove_all_file_history(Some(id));
                    self.refresh_entries();
                }
            }
            HistoryAction::Clear(source) => {
                let result = match (source, self.history_page.device_filter()) {
                    (Source::Phone, Some(key)) => self.history.clear_phone(key),
                    _ => self.history.clear(Some(source)),
                };
                if result.is_err() {
                    self.set_status(message!("无法清空历史"), StatusTone::Warning);
                } else {
                    if let (Source::Phone, Some(key)) = (source, self.history_page.device_filter())
                    {
                        self.images.cancel(Operation::HeldHistory(key));
                        self.with_phone(key, |h| {
                            h.phone.history_epoch = h.phone.history_epoch.wrapping_add(1)
                        });
                    } else {
                        self.images.invalidate_history(source);
                    }
                    for row in self.history_page.cleared_file_sources(source) {
                        self.remove_all_file_history(Some(row));
                    }
                    self.refresh_entries();
                }
            }
            HistoryAction::Enable(source) => {
                let setting = match source {
                    Source::Phone => SettingSwitch::History,
                    Source::Pc => SettingSwitch::PcHistory,
                };
                if !self.phone.settings.switch(setting).0 {
                    self.settings_action(SettingsAction::Toggle(setting), now);
                }
            }
            HistoryAction::RespondToOffer { id, accept } => {
                let owner = self
                    .phones()
                    .find(|p| {
                        p.offer
                            .presentations(p.settings.language())
                            .any(|o| o.id == id)
                    })
                    .map(|p| p.key);
                if let Some(key) = owner {
                    self.with_phone(key, |h| h.answer_file_offer(id, accept));
                }
            }
            HistoryAction::CancelUpload(id) => self.with_task(id, |h| h.cancel_upload(id)),
            HistoryAction::UpdateShortcut(id) => {
                // Settings stay on the task's owner, even when another paired phone
                // was last managed. Never redirect a retired task to that phone.
                let owner = self.phones().find(|p| p.sender.owns(id)).map(|p| p.key);
                let Some(key) = owner else { return };
                if self.phone.settings.forgetting() || self.driver_install.is_some() {
                    return;
                }
                if self.phone.key != key || self.phone.settings.managing != Some(key) {
                    self.manage_phone(key, now);
                }
                if self.phone.key == key {
                    self.phone.settings.managing = Some(key);
                    // Navigation clears setup. Open it afterwards so the existing
                    // settings view scrolls to the QR and the legacy-mode button.
                    self.navigate(Screen::Settings, now);
                    self.settings_action(SettingsAction::ShowFileShortcut, now);
                }
            }
            HistoryAction::Retry => self.settings_action(SettingsAction::Retry, now),
            HistoryAction::ResumeSync => self.set_pause(crate::pause::Pause::Off, now),
            HistoryAction::OpenSettings => self.navigate(Screen::Settings, now),
            HistoryAction::OpenGitHub => {
                if driver::open_url("https://github.com/xgod1862/CopiaGo").is_err() {
                    self.set_status(message!("无法打开浏览器"), StatusTone::Warning);
                }
            }
            HistoryAction::ChangeReceiveFolder => {
                self.phone.settings.set_notice(None);
                self.receive_folder(true);
            }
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
        if self.folder_task.is_some() && action == SettingsAction::TemporaryReceipts {
            self.show_feedback(&message!("请先完成文件选择"));
            return;
        }
        if matches!(
            action,
            SettingsAction::ShowFileShortcut
                | SettingsAction::CancelFileShortcut
                | SettingsAction::ConfirmFileShortcut
                | SettingsAction::ConfirmUnifiedShortcut
        ) {
            diagnostic::event(format_args!("event=file_shortcut_setup action={action:?}"));
        }
        let connection = self.phone.settings.connection().clone();
        let was_available = self.phone.settings.notice().is_some();
        if let Some(effect) = self.phone.settings.activate(action, now) {
            match effect {
                SettingsEffect::SettingChanged(change) => self.setting_changed(change, now),
                SettingsEffect::ChooseReceiveFolder => self.receive_folder(true),
                SettingsEffect::OpenReceiveFolder => self.receive_folder(false),
                SettingsEffect::SetExplorerMenu(enabled) => self.change_explorer_menu(enabled),
                SettingsEffect::SetStartupEnabled(enabled) => {
                    let result =
                        startup::set_startup_enabled(enabled).and_then(|()| super::read_startup());
                    self.phone.settings.complete_startup(result);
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
                    self.phone.settings.set_notice(Some(notice));
                }
                SettingsEffect::ChooseShareFiles => self.choose_share_files(),
                SettingsEffect::ShowPcHistory => {
                    self.history_page.open_pc_history();
                    self.navigate(Screen::History, now);
                    return;
                }
                SettingsEffect::ShowHistory => {
                    self.navigate(Screen::History, now);
                    return;
                }
                SettingsEffect::ShowPairingGuide => {
                    if action == SettingsAction::OpenPairingGuide {
                        // Apple support may have been installed since PC-only startup.
                        self.show(Screen::Guide, now, "settings");
                    } else {
                        self.navigate(Screen::Guide, now);
                    }
                    return;
                }
                SettingsEffect::ShowSettings => {
                    self.navigate(Screen::Settings, now);
                    return;
                }
                SettingsEffect::OpenUpdate => self.open_update(),
                SettingsEffect::DownloadUpdate => {
                    self.updater.download(self.phone.settings.language());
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
                        self.phone.settings.set_notice(Some(notice));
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
        ) && self.phone.settings.notice().is_some()
        {
            diagnostic::event(format_args!("event=file_shortcut_set result=failed"));
        }
        if self.popup.screen() == Screen::History
            && let Some(notice) = self
                .phone
                .settings
                .notice()
                .filter(|_| !was_available)
                .cloned()
        {
            self.set_status(notice, StatusTone::Warning);
        }
        self.redraw(now);
    }

    pub(super) fn setting_changed(&mut self, change: SettingsChange, now: Instant) {
        // Invalidate the queued command before reloading preferences. Enabling
        // an option again cannot grant permission to an earlier copy.
        for phone in std::iter::once(&mut self.phone).chain(self.peers.values_mut()) {
            phone.outgoing.revoke_image_setting(&change);
        }
        if matches!(change, SettingsChange::ReceiveFolder(_)) {
            self.last_saved = None;
        }
        for peer in self.peers.values_mut() {
            peer.settings.reload();
        }
        if matches!(change, SettingsChange::Theme(_)) {
            // The normal redraw applies appearance changes without touching clipboard sync.
            return;
        }
        self.images.settings_changed(&change);
        self.clipboard_sync.update_settings(
            self.phone.settings.settings().clone(),
            self.clipboard.sequence_number(),
        );
        if matches!(change, SettingsChange::SaveSyncedPhotos(false)) {
            self.stop_synced_photos(false);
        }
        if matches!(change, SettingsChange::PushImageFiles(false)) {
            for key in self.online_keys() {
                self.with_phone(key, |host| host.stop_synced_photos(true));
            }
        }
        if matches!(change, SettingsChange::Push(false))
            || matches!(&change, SettingsChange::PushTypes(kinds) if !kinds.contains(&copiago_core::settings::SyncKind::Image))
        {
            for key in self.online_keys() {
                self.with_phone(key, |host| host.stop_synced_photos(false));
            }
        }
        // The manual ZIP preference applies to the next selection only.
        // Never abort an automatic save or discard its receipt when it changes.
        if matches!(change, SettingsChange::ZipSingleFile(_))
            && !self.phone.settings.settings().file_shortcut
        {
            self.invalidate_picker();
        }
        if matches!(
            change,
            SettingsChange::SavePhotos(false) | SettingsChange::FileShortcut(_)
        ) {
            self.phone.pushes.stop_photos(false);
        }
        if matches!(change, SettingsChange::SavePhotos(_)) {
            self.invalidate_picker();
        }
        if matches!(
            change,
            SettingsChange::FileShortcut(_) | SettingsChange::ConfirmUnifiedShortcut
        ) || (matches!(change, SettingsChange::SavePhotos(false))
            && self.phone.sender.has_photos())
        {
            self.history_page.clear_file_hint();
            self.invalidate_picker();
            if !self.stop_receipt_wait() {
                let cancelled = self.phone.sender.cancel_before_write();
                if self.phone.sender.upload_status().is_some() {
                    let notice = if cancelled {
                        message!("发送方式已变化，已取消发送")
                    } else {
                        message!("文件已提交发送，无法撤回，请在 iPhone 上确认")
                    };
                    self.set_status(notice, StatusTone::Muted);
                }
                if !cancelled && let Some(row) = self.phone.sender.detach_source() {
                    self.history_page.cancel_send(row);
                }
                if cancelled && let Some(row) = self.phone.sender.cancel("mode_changed") {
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
                self.phone.sender.first = enabled;
            }
            SettingsChange::ConfirmUnifiedShortcut => {
                diagnostic::event(format_args!(
                    "event=file_shortcut_set enabled=true protocol=2"
                ));
                self.phone.sender.first = false;
            }
            SettingsChange::Language(_) => {
                let language = self.phone.settings.language();
                self.history_page.set_language(language);
                self.tray.set_menu_labels(super::menu_labels(language));
                if self.explorer.enabled() == Some(true) {
                    self.change_explorer_menu(true);
                }
            }
            SettingsChange::History(_)
            | SettingsChange::PcHistory(_)
            | SettingsChange::AllHistory(_) => {
                diagnostic::event(format_args!(
                    "event=history_settings pc_history={} phone_history={}",
                    self.phone.settings.settings().pc_history,
                    self.phone.settings.settings().history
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
                self.phone.settings.set_connection(connection);
                // Explain the cause and the repair button, but never raise an
                // administrator prompt the user did not ask for: "Connect" is not
                // consent to change a system service.
                self.phone.settings.set_diagnosis(check.notice);
                return;
            }
        }
        if self.phone.worker.commands.try_send(command).is_ok() {
            // A user-started attempt deserves a fresh Apple service check.
            self.phone.connection.refresh_service_check();
            let connection = self.phone.settings.connection();
            self.set_status(connection.default_detail(), StatusTone::Muted);
            diagnostic::event(format_args!(
                "event=connection_requested phase={:?}",
                self.phone.settings.connection().phase
            ));
        } else {
            self.phone.settings.set_connection(previous);
            self.phone
                .settings
                .set_notice(Some(message!("同步进程已停止，请重新打开应用")));
        }
    }

    fn begin_forget(&mut self) {
        if self.peers.values().any(super::phones::Phone::online) {
            self.images.cancel_phone(self.phone.key);
        } else {
            self.images.cancel_session(self.phone.key);
        }
        self.history_page.clear_file_hint();
        self.invalidate_picker();
        if !self.stop_receipt_wait()
            && let Some(row) = self.phone.sender.cancel("forget")
        {
            self.history_page.send_failed(row);
        }
        if self
            .phone
            .worker
            .commands
            .try_send(DeviceCommand::Forget)
            .is_err()
        {
            self.phone.settings.complete_forget(false);
            self.set_status(message!("无法删除配对记录"), StatusTone::Warning);
        } else {
            self.clipboard_sync.connected(self.any_online());
        }
    }

    pub(super) fn finish_forget(&mut self, success: bool) {
        if !self.phone.settings.forgetting() {
            return;
        }
        self.phone.settings.complete_forget(success);
        diagnostic::event(format_args!("event=forget success={success}"));
        self.interrupt_broadcasts();
        super::sync::retire_forgotten_session(
            &mut self.phone.outgoing,
            &mut self.phone.offer,
            &mut self.phone.pushes,
            success,
        );
        if success {
            if self.pending_source == Some(self.phone.key) {
                self.clipboard_sync.forget();
                self.pending_source = None;
            }
            self.retire = Some(self.phone.key);
            self.reset_connection_feedback();
            self.set_status(
                message!("已忘记 iPhone。请用数据线连接后重新配对"),
                StatusTone::Muted,
            );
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
        self.phone.connection.refresh_service_check();
        if let Some(action) = self.phone.settings.complete_driver(state, notice) {
            let previous = self.phone.settings.connection().clone();
            let command = match self.phone.settings.activate(action, Instant::now()) {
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
            self.phone.settings.set_notice(Some(warning.clone()));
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
