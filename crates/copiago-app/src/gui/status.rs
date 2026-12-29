use std::time::{Duration, Instant};

use copiago_core::{
    DeviceInfo, diagnostic,
    i18n::{Message, message},
};
use copiago_device::{ConnState, DeviceEvent};
use copiago_ui::{
    history::{HistoryStatus, StatusTone, SyncBanner},
    settings_page::{ConnectionPhase, DriverState, SettingsAction},
};
use copiago_win::tray::{NotificationKind, TrayIconState};
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

use super::{Host, Screen};
use crate::{
    connection_history::{ConnectionHistory, WifiOutcome},
    service::UsbPresence,
};

const ICON_GRACE: Duration = Duration::from_secs(30);
const DISCONNECT_NOTICE: Duration = Duration::from_secs(300);
const PROGRESS_COMPLETE: Duration = Duration::from_millis(1560);

#[derive(Default)]
pub(super) struct ConnectionFeedback {
    pub(super) history: ConnectionHistory,
    pending_device: Option<DeviceInfo>,
    disconnected_at: Option<Instant>,
    last_connected: Option<String>,
    notice_sent: bool,
    awaiting_wireless: bool,
    just_forgot: bool,
    usb_missing: u32,
    /// Whether the current waiting status displayed a VPN hint.
    pub(super) vpn_adapter_active: bool,
    /// Diagnosis for the current run of "Apple service unavailable" statuses. Background
    /// reconnects repeat that status every few seconds; the check runs once per run.
    service_check: Option<(DriverState, Option<Message>)>,
    complete_until: Option<Instant>,
    icon_due: Option<Instant>,
}

impl ConnectionFeedback {
    fn offer_usb_repair(
        &mut self,
        presence: UsbPresence,
        installed: impl FnOnce() -> bool,
    ) -> bool {
        // Only the classic Windows service supports the elevated restart.
        // Never offer it for a missing cable or an explicit driver problem.
        let detected = matches!(presence, UsbPresence::Working | UsbPresence::PhotoOnly);
        self.usb_missing = if detected {
            self.usb_missing.saturating_add(1)
        } else {
            0
        };
        self.usb_missing >= 2 && installed()
    }

    /// Forgets the cached Apple service diagnosis, so the next service failure is checked
    /// again. Called when the user starts an attempt or a repair finishes.
    pub(super) fn refresh_service_check(&mut self) {
        self.service_check = None;
    }

    pub fn deadline(&self, phase: ConnectionPhase) -> Option<Instant> {
        let notice = self
            .disconnected_at
            .filter(|_| !self.notice_sent && !phase.can_continue())
            .map(|at| at + DISCONNECT_NOTICE);
        [self.icon_due, notice, self.complete_until]
            .into_iter()
            .flatten()
            .min()
    }
}

impl Host<'_> {
    pub(super) fn device_event(&mut self, event: DeviceEvent, now: Instant) {
        if self.phone.settings.forgetting()
            && !matches!(
                event,
                DeviceEvent::ForgetResult(_) | DeviceEvent::FileTargetChanged(_)
            )
        {
            return;
        }
        if event.is_observation()
            && !self
                .pause
                .control
                .current()
                .accepts(self.phone.incoming_epoch)
        {
            return;
        }
        if event.is_observation() || matches!(event, DeviceEvent::FileTargetChanged(_)) {
            self.phone.pushes.invalidate_images();
        }
        if self.phone.outgoing.observe_device_event(&event) {
            if matches!(event, DeviceEvent::FileTargetChanged(_)) {
                self.images.cancel_phone(self.phone.key);
            } else {
                self.images.cancel_observation(self.phone.key);
            }
        }
        if self.pending_source == Some(self.phone.key) {
            self.clipboard_sync.observe_device_event(&event);
        }
        if matches!(event, DeviceEvent::Clip { .. }) {
            self.phone.outgoing.allow_resend();
            self.pending_source = Some(self.phone.key);
        }

        match event {
            DeviceEvent::SyncBoundary(epoch) => self.phone.incoming_epoch = epoch,
            DeviceEvent::WifiAttempt { summary, error } => {
                let outcome = match error {
                    Some(copiago_device::WifiProbeError::NoEndpoint) => WifiOutcome::NoEndpoint,
                    Some(_) => WifiOutcome::Failed,
                    None => WifiOutcome::TunnelReady,
                };
                self.phone.connection.history.attempt(summary, outcome, now);
            }
            DeviceEvent::FileTargetChanged(epoch) => {
                self.phone.connection.history = ConnectionHistory::default();
                self.phone.offer.clear();
                self.history_notice = None;
                self.invalidate_picker();
                self.phone.sender.switch_target(epoch);
                if self.peers.is_empty() {
                    self.history_page.clear_send_target();
                }
            }
            DeviceEvent::Status(state, detail) => self.connection_status(state, detail, now),
            DeviceEvent::DeviceInfo(info) => {
                let mut connection = self.phone.settings.connection().clone();
                if connection.device.is_some() {
                    connection.device = Some(info);
                    self.phone.settings.set_connection(connection);
                } else {
                    self.phone.connection.pending_device = Some(info);
                }
            }
            DeviceEvent::PairingPrompt(message) => {
                self.connection_status(ConnState::Pairing, message, now);
            }
            DeviceEvent::DeveloperServicesMissing { wireless } => {
                diagnostic::event(format_args!(
                    "event=developer_services_missing wireless={wireless}"
                ));
            }
            DeviceEvent::SetupProgress(stage, received) => {
                let mut connection = self.phone.settings.connection().clone();
                connection.progress = Some((stage, received));
                self.phone.settings.set_connection(connection);
                if let Some(total) = received.total_bytes {
                    diagnostic::event(format_args!(
                        "event=setup_progress stage={stage:?} bytes={} total={total}",
                        received.received_bytes
                    ));
                } else {
                    diagnostic::event(format_args!("event=setup_progress stage={stage:?}"));
                }
            }
            DeviceEvent::Clip {
                clip,
                while_disconnected,
                observed_at,
                image_trace,
            } => self.on_phone_copy(clip, while_disconnected, observed_at, image_trace),
            DeviceEvent::ClipboardCleared => {
                self.invalidate_paste();
                self.clear_waiting_offer();
                self.history_notice = None;
            }
            DeviceEvent::Unsupported { kind } => {
                self.invalidate_paste();
                self.clear_waiting_offer();
                self.explain(message!(
                    "iPhone 上复制了{kind}，目前只同步文字、图片和「文件」App 里的文件",
                    kind = kind
                ));
            }
            DeviceEvent::RemoteClipboard => {
                self.invalidate_paste();
                self.clear_waiting_offer();
                diagnostic::event(format_args!("event=pull_remote_clipboard"));
                self.explain(message!(
                    "iPhone 剪贴板里是从 Mac 等设备通过「通用剪贴板」接力来的内容，苹果不允许再转给电脑，未同步。如需同步，请在 iPhone 上粘贴后重新复制"
                ));
            }
            DeviceEvent::ReadFailed {
                kind,
                image,
                image_group,
                timed_out,
            } => {
                self.invalidate_paste();
                self.clear_waiting_offer();
                diagnostic::event(format_args!("event=pull_unreadable timed_out={timed_out}"));
                let notice = if image_group && !timed_out {
                    message!(
                        "未收到完整的图片组，整组未同步。请确认原图已下载，分批复制（每批最多 50 张、合计 64 MB）"
                    )
                } else if timed_out && image {
                    // Photos kept in iCloud must download before the phone can hand
                    // them over; a screenshot is always local.
                    message!(
                        "iPhone 上的图片读取超时，未同步到电脑。请保持手机解锁后重新复制；相册照片若存储在 iCloud，请先在「照片」中打开原图等待加载完成，或改用截图"
                    )
                } else if timed_out {
                    message!(
                        "iPhone 上的{kind}读取超时，未同步到电脑。请在手机上重新复制一次",
                        kind = kind
                    )
                } else {
                    message!(
                        "iPhone 复制了{kind}，但没有提供可读取的数据，未同步到电脑。请重新复制一次；仍不行可先保存到本机（如存入相册或「文件」App）后再复制",
                        kind = kind
                    )
                };
                if !self.popup.visible() {
                    self.notify(&notice, false, NotificationKind::Standard);
                }
                self.set_status(notice, StatusTone::Warning);
            }
            DeviceEvent::FileOffer(offer, observed_at) => {
                self.invalidate_paste();
                self.on_file_offer(offer, observed_at);
            }
            DeviceEvent::UploadProgress(id, progress) => {
                self.phone.sender.update_upload(id, progress)
            }
            DeviceEvent::UploadResult(id, result) => self.upload_finished(id, result),
            DeviceEvent::FileProgress(id, progress) => self.on_file_progress(id, progress),
            DeviceEvent::FileResult(id, result) => self.on_file_result(id, result),
            // The regular event-loop redraw reads the shared write state.
            DeviceEvent::FileWriteStarted(id) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=queue result=writing"
                ));
            }
            DeviceEvent::PushResult(id, result) => self.on_push_result(id, result),
            DeviceEvent::ForgetResult(success) => self.finish_forget(success),
            DeviceEvent::Error(message) => {
                self.notify(&message, true, NotificationKind::Standard);
                self.set_status(message, StatusTone::Warning);
            }
        }
    }

    fn connection_status(&mut self, state: ConnState, detail: Message, now: Instant) {
        let usb_fallback = matches!(state, ConnState::Connected { wireless: false })
            && self.phone.connection.history.repeated_failure();
        let detail = self.network_hint(state, detail, now);
        let detail = if usb_fallback {
            Message::new(copiago_ui::settings_page::USB_WIFI_UNAVAILABLE)
        } else {
            detail
        };
        let mut connection = self.phone.settings.connection().clone();
        let previous = connection.phase;
        let phase = connection_phase(state);
        connection.phase = phase;
        connection.progress = None;
        let mut show_guide = false;
        let repeated = connection.detail.as_ref() == Some(&detail);
        let mut detail = detail;
        let service_failed = detail == Message::new(copiago_device::APPLE_SERVICE_UNAVAILABLE);
        // Background reconnects pass through Connecting between every failure, so only a
        // settled status other than the service failure ends the run. User-started
        // attempts and finished repairs clear the cache through refresh_service_check.
        if !service_failed && !phase.busy() {
            self.phone.connection.service_check = None;
        }
        if service_failed && self.driver_install.is_none() {
            let fresh = self.phone.connection.service_check.is_none();
            // The worker reached this state because the device list could not be read,
            // so a listening port alone is not a pass. The check can take 300 ms.
            let (driver, notice) = self
                .phone
                .connection
                .service_check
                .get_or_insert_with(|| {
                    let check = super::driver::diagnose(true);
                    (check.state, check.notice)
                })
                .clone();
            if connection.device.is_none() || state == ConnState::Hold {
                if fresh {
                    // An explicit retry of a saved phone can land here after upgrading. Keep
                    // the device, so Settings still offers Forget, and open the guide with
                    // the repair controls (see ConnectionState::repairing_paired).
                    if connection.device.is_some() {
                        show_guide = self.popup.visible() && self.popup.screen() != Screen::Guide;
                    }
                    connection.driver = driver;
                    self.phone.settings.set_diagnosis(notice);
                }
            } else if notice.is_some() {
                // A paired phone reconnecting in the background. The repair controls live
                // in the guide, which "Retry now" opens through the same Hold path.
                detail = message!(
                    "电脑上的 Apple 连接服务不可用，暂时无法使用 USB。可在设置中点「立即重试」修复。"
                );
            }
        }
        if self.driver_install.is_none()
            && detail == Message::new(copiago_device::NO_USB_IPHONE)
            && !repeated
        {
            // "No iPhone" covers a charge-only cable, a missing Apple driver and a locked
            // phone alike. What Windows sees on USB tells them apart.
            let snapshot = crate::service::usb_snapshot();
            let presence = snapshot.presence;
            let repair = phase == ConnectionPhase::Setup
                && self.phone.connection.offer_usb_repair(presence, || {
                    crate::service::inspect().installed == Some(true)
                });
            diagnostic::event(format_args!(
                "event=usb_presence {snapshot} mux_usb=0 consecutive_misses={} repair_offered={repair}",
                self.phone.connection.usb_missing
            ));
            let notice =
                super::driver::explain_missing_iphone(&mut connection.driver, presence, repair);
            if phase == ConnectionPhase::Setup {
                detail = notice.clone();
            }
            self.phone.settings.set_diagnosis(Some(notice));
        } else if !phase.busy() && detail != Message::new(copiago_device::NO_USB_IPHONE) {
            self.phone.connection.usb_missing = 0;
        }
        if self.phone.connection.just_forgot && state == ConnState::Setup {
            connection.detail = Some(message!("已忘记 iPhone。请用数据线连接后重新配对"));
        } else {
            self.phone.connection.just_forgot = false;
            connection.detail = Some(detail.clone());
        }

        if let ConnectionPhase::Connected { wireless } = phase {
            if self.driver_install.is_none() {
                connection.driver = DriverState::Ready;
            }
            self.phone.connection.history.connected(wireless);
            self.clipboard_sync.connected(true);
            let transport = if wireless { "wifi" } else { "usb" };
            diagnostic::event(format_args!("event=connected transport={transport}"));
            if previous.busy() {
                self.phone.connection.complete_until = Some(now + PROGRESS_COMPLETE);
            }
            if self.phone.connection.notice_sent {
                self.notify(
                    &message!("已重新连接 iPhone"),
                    false,
                    NotificationKind::Standard,
                );
            }
            self.last_alert = None;
            self.phone.connection.notice_sent = false;
            self.phone.connection.disconnected_at = None;
            self.phone.connection.icon_due = None;
            if connection.device.is_none() {
                connection.device = Some(
                    self.phone
                        .connection
                        .pending_device
                        .take()
                        .unwrap_or_default(),
                );
                connection.first_connection = true;
                self.phone.connection.awaiting_wireless = !wireless;
                let message = Message::new(if wireless {
                    "已通过 Wi-Fi 连接 iPhone，可以拔掉数据线。"
                } else if usb_fallback {
                    copiago_ui::settings_page::USB_WIFI_UNAVAILABLE
                } else {
                    "已通过 USB 连接 iPhone。拔线后会尝试通过 Wi-Fi 连接。"
                });
                self.notify(&message, false, NotificationKind::Onboarding);
                show_guide = !self.popup.visible();
            } else if wireless && self.phone.connection.awaiting_wireless {
                self.phone.connection.awaiting_wireless = false;
                self.notify(
                    &message!("已通过 Wi-Fi 连接 iPhone，在手机上复制即可同步到电脑"),
                    false,
                    NotificationKind::Onboarding,
                );
            }
        } else {
            self.phone.outgoing.allow_resend();
            self.file_disconnected();
            if matches!(previous, ConnectionPhase::Connected { .. }) {
                self.phone.pushes.invalidate_images();
                self.phone.outgoing.cancel_queued_image();
                self.interrupt_broadcasts();
                self.images.cancel_phone(self.phone.key);
                if !self.peers.values().any(super::phones::Phone::online) {
                    self.images.cancel_session(self.phone.key);
                }
                self.phone.connection.last_connected = Some(local_minute());
                self.phone.connection.disconnected_at = Some(now);
                self.phone.connection.icon_due = Some(now + ICON_GRACE);
            }
            if phase == ConnectionPhase::Error
                || (phase.can_continue() && connection.device.is_some())
            {
                self.notify(&detail, true, NotificationKind::Standard);
            }
            self.phone.connection.complete_until = None;
            if !matches!(
                phase,
                ConnectionPhase::Connecting | ConnectionPhase::Pairing
            ) {
                self.clear_waiting_offer();
            }
            if diagnostic::verbose() || !matches!(state, ConnState::Connecting | ConnState::Waiting)
            {
                diagnostic::event(format_args!("event=status state={state:?}"));
            }
        }

        let retry_hint = self
            .phone
            .settings
            .retry_hint()
            .filter(|_| phase == ConnectionPhase::Connecting);
        let tone = match phase {
            ConnectionPhase::Connecting if retry_hint.is_some() => StatusTone::Warning,
            ConnectionPhase::Connected { .. } => StatusTone::Success,
            ConnectionPhase::Waiting
            | ConnectionPhase::DeveloperMode
            | ConnectionPhase::RetryRequired
            | ConnectionPhase::Error => StatusTone::Warning,
            ConnectionPhase::Setup if detail != message!("连接并信任你的 iPhone") => {
                StatusTone::Warning
            }
            _ => StatusTone::Muted,
        };
        let status_detail = retry_hint.cloned().unwrap_or_else(|| detail.clone());
        let message = if matches!(
            state,
            ConnState::Connecting | ConnState::Waiting | ConnState::Error
        ) && let Some(time) = &self.phone.connection.last_connected
        {
            message!(
                "{status}（上次连接 {time}）",
                status = status_detail,
                time = time
            )
        } else {
            retry_hint
                .cloned()
                .or_else(|| connection.detail.clone())
                .unwrap_or(detail)
        };
        // The panel shows connection changes as its own tips and banner.
        self.history_notice = Some((message, tone));
        self.phone.settings.set_connection(connection);
        if show_guide {
            self.show(Screen::Guide, now, "connection");
        }
    }

    pub(super) fn connection_tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.phone.connection.icon_due.is_some_and(|at| now >= at) {
            self.phone.connection.icon_due = None;
            changed = true;
        }
        if self
            .phone
            .connection
            .complete_until
            .is_some_and(|at| now >= at)
        {
            self.phone.connection.complete_until = None;
            changed = true;
        }
        if !self.phone.connection.notice_sent
            && !self.phone.settings.connection().phase.can_continue()
            && self
                .phone
                .connection
                .disconnected_at
                .is_some_and(|at| now >= at + DISCONNECT_NOTICE)
        {
            self.phone.connection.notice_sent = true;
            self.notify(
                &message!(
                    "iPhone 已断开 {minutes} 分钟，正在自动重连。可在 CopiaGo 中查看连接状态。",
                    minutes = DISCONNECT_NOTICE.as_secs() / 60
                ),
                false,
                NotificationKind::Standard,
            );
        }
        changed
    }

    pub(super) fn publish(&mut self) {
        let views = self.views();
        self.phone
            .settings
            .set_explorer_menu(self.explorer.enabled());
        let count = views.iter().filter(|p| p.online).count();
        let multi = views.len() > 1;
        self.phone.settings.phones = views.clone();
        self.history_page.set_phones(views);

        let connection = self.phone.settings.connection();
        let phase = connection.phase;
        let name = if multi {
            copiago_core::i18n::tr!(
                self.phone.settings.language(),
                "已连接 {count} 台",
                count = count
            )
            .into_owned()
        } else {
            self.phone
                .settings
                .phones
                .first()
                .map(|v| v.title.clone())
                .unwrap_or_default()
        };
        let upload = self.phone.sender.upload_status();
        let detail = upload.as_ref().map(|(_, msg, _)| msg.clone()).or_else(|| {
            self.history_notice
                .as_ref()
                .map(|(detail, _)| detail.clone())
                .or_else(|| connection.detail.clone())
        });
        let language = self.phone.settings.language();
        let connected = count > 0;
        let icon = if connected {
            TrayIconState::Connected
        } else if phase.can_continue() || phase == ConnectionPhase::Error {
            TrayIconState::Error
        } else if self.phone.connection.icon_due.is_some() {
            TrayIconState::Connected
        } else {
            TrayIconState::Disconnected
        };
        self.tray.set_icon_state(icon);
        let default = connection.default_detail();
        let pause = self.pause.banner(self.phone.settings.settings().pc_history);
        self.tray.set_paused(pause.is_some());
        let epoch = self.pause.control.current();
        let sync_banner = SyncBanner::for_phones(
            pause,
            self.phones()
                .filter(|p| p.online())
                .map(|p| epoch.accepts(p.incoming_epoch)),
        );
        let sync_message = sync_banner.as_ref().map(SyncBanner::message);
        let tooltip = if let Some(status) = &sync_message {
            status.render(language)
        } else if matches!(
            connection.progress,
            Some((copiago_core::ddi::DdiStage::Download, _))
        ) {
            message!("正在将 iPhone 开发组件下载到电脑…").render(language)
        } else {
            detail.as_ref().unwrap_or(&default).render(language)
        };
        let mut title = String::from("CopiaGo");
        if connected && !name.is_empty() {
            title.push_str(" · ");
            title.push_str(&name);
        }
        if !tooltip.is_empty() {
            title.push_str(" · ");
            title.push_str(&tooltip);
        }
        self.tray.set_tooltip(&title);
        self.tray.set_has_latest(self.clipboard_sync.has_pending());
        self.history_page.set_status(HistoryStatus {
            sync_banner,
            connection: if connected {
                copiago_ui::components::Status::Connected
            } else {
                self.phone.settings.connection_status()
            },
            device_name: name,
            // The disconnect banner explains the connection, never a file or sync notice.
            detail: self
                .phone
                .settings
                .retry_hint()
                .cloned()
                .or_else(|| connection.detail.clone()),
            upload_id: upload.as_ref().and_then(|(id, _, _)| *id),
            upload_detail: upload.map(|(_, msg, _)| msg),
            awaiting_receipt: self.phone.sender.awaiting_receipt(),
            can_retry: self.phone.settings.can_activate(SettingsAction::Retry),
        });
        let filter = self.history_page.device_filter();
        let mut offers = Vec::new();
        for phone in self
            .phones()
            .filter(|p| filter.is_none_or(|key| p.key == key))
        {
            for mut offer in phone.offer.presentations(language) {
                if multi
                    && let Some(view) = self
                        .phone
                        .settings
                        .phones
                        .iter()
                        .find(|v| v.key == phone.key)
                {
                    offer.metadata = format!("{} · {}", view.title, offer.metadata);
                }
                offers.push(offer);
            }
        }
        offers.sort_by_key(|o| o.id);
        self.history_page.set_offers(offers);
        self.publish_card();
        for key in self.peers.keys().copied().collect::<Vec<_>>() {
            self.with_phone(key, |h| h.publish_card());
        }
    }

    /// Updates the stream card of the current panel or picker send.
    pub(super) fn publish_card(&mut self) {
        let connected = matches!(
            self.phone.settings.connection().phase,
            ConnectionPhase::Connected { .. }
        );
        // Per-item retry relaunches the batch shortcut, so it needs that setting.
        let can_retry = connected
            && (self.phone.sender.batch_open().is_none()
                || self.phone.settings.settings().file_shortcut);
        if let Some(mut card) = self.phone.sender.refresh_card(can_retry) {
            if !self.peers.is_empty()
                && let Some(v) = self.views().into_iter().find(|v| v.key == self.phone.key)
            {
                for row in &mut card.rows {
                    row.name = format!("{} · {}", v.title, row.name);
                }
            }
            self.history_page.upsert_phone_card(self.phone.key, card);
        }
    }

    /// An active virtual adapter is a clue, not proof it blocked discovery.
    fn network_hint(&mut self, state: ConnState, detail: Message, now: Instant) -> Message {
        let adapter = if copiago_device::NETWORK_WAIT_HINTS
            .iter()
            .any(|&hint| detail == Message::new(hint))
        {
            super::network::vpn_adapter()
        } else {
            None
        };
        let already_reported = self.phone.connection.vpn_adapter_active;
        // A reconnect attempt in between two waits isn't a fresh adapter check.
        if state != ConnState::Connecting || adapter.is_some() {
            self.phone.connection.vpn_adapter_active = adapter.is_some();
        }
        if adapter.is_some() && (!already_reported || diagnostic::verbose()) {
            // The adapter name is user-chosen, so only record that one was found.
            diagnostic::event(format_args!("event=vpn_adapter_active"));
        }
        if detail == Message::new(copiago_device::WAITING_FOR_IPHONE) {
            if self.phone.connection.history.prolonged_search(now) {
                return message!("仍未发现 iPhone。网络可能限制设备发现，请换 Wi-Fi 或用数据线。");
            }
            if let Some(adapter) = adapter {
                return message!(
                    "检测到 VPN 或代理网卡「{adapter}」。请检查是否允许局域网连接。",
                    adapter = adapter
                );
            }
        }
        detail
    }

    pub(super) fn reset_connection_feedback(&mut self) {
        self.phone.connection = ConnectionFeedback {
            just_forgot: true,
            ..ConnectionFeedback::default()
        };
        self.last_alert = None;
    }
}

fn connection_phase(state: ConnState) -> ConnectionPhase {
    match state {
        ConnState::Idle | ConnState::Setup => ConnectionPhase::Setup,
        ConnState::Pairing => ConnectionPhase::Pairing,
        ConnState::Waiting => ConnectionPhase::Waiting,
        ConnState::Connecting => ConnectionPhase::Connecting,
        ConnState::Developer => ConnectionPhase::DeveloperMode,
        ConnState::Connected { wireless } => ConnectionPhase::Connected { wireless },
        ConnState::Hold => ConnectionPhase::RetryRequired,
        ConnState::Unsupported | ConnState::Error => ConnectionPhase::Error,
    }
}

pub(super) fn device_title(device: &DeviceInfo) -> &str {
    [&*device.name, &*device.model]
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or("iPhone")
}

#[test]
fn apple_service_repair_requires_repeated_empty_lists_and_an_installed_service() {
    let mut feedback = ConnectionFeedback::default();
    assert!(!feedback.offer_usb_repair(UsbPresence::Working, || true));
    assert!(!feedback.offer_usb_repair(UsbPresence::PhotoOnly, || false));
    assert!(feedback.offer_usb_repair(UsbPresence::Working, || true));
    assert_eq!(feedback.usb_missing, 3);
    assert!(!feedback.offer_usb_repair(UsbPresence::DriverProblem, || true));
    assert_eq!(feedback.usb_missing, 0);
    assert!(!feedback.offer_usb_repair(UsbPresence::Working, || true));
}

fn local_minute() -> String {
    let mut time = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
    // SAFETY: GetLocalTime initializes the supplied SYSTEMTIME.
    let time = unsafe {
        GetLocalTime(time.as_mut_ptr());
        time.assume_init()
    };
    format!("{:02}:{:02}", time.wHour, time.wMinute)
}
