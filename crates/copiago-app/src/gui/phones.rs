//! The desktop owns one clipboard listener. Each phone owns its transport,
//! command queue, pairing controls, receive offer and file task.
use super::*;
use crate::file_task::{Mode, Request};
use copiago_core::{files, history::StoredClip, i18n::message};
use copiago_device::DeviceEvent;
use copiago_ui::{
    history::HistoryRowId,
    settings_page::{ConnectionPhase, PhoneView},
};

pub(super) fn next_task() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) enum PendingSend {
    Local(Request<HistoryRowId>),
    Received(HistoryRowId, crate::file_task::HistoryOrigin<HistoryRowId>),
}

pub(super) struct Phone {
    pub key: i64,
    pub worker: DeviceWorker,
    pub connection: ConnectionFeedback,
    pub settings: SettingsState,
    pub offer: FileUi,
    pub pushes: PushTracker,
    pub sender: file_send::FileSender,
    pub outgoing: ClipboardSync,
    /// Only observations after the worker's fresh pasteboard baseline are eligible.
    pub incoming_epoch: copiago_device::SyncEpoch,
    pub history_epoch: u64,
}

pub(super) fn phone_settings(
    root: &std::path::Path,
    key: i64,
    paired: bool,
    startup: StartupState,
) -> SettingsState {
    let mut state = SettingsState::load(root, VERSION);
    let profile = phone_dir(root, key);
    state.set_connection(ConnectionState {
        device: paired.then(|| DeviceInfo::load(&profile)),
        driver: if paired {
            Default::default()
        } else {
            driver::detect()
        },
        ..Default::default()
    });
    state.bind_profile(profile);
    state.set_startup(startup);
    state
}

impl Phone {
    pub fn start(
        root: &std::path::Path,
        key: i64,
        settings: SettingsState,
        waker: window::WindowWaker,
        dispatch: &mpsc::Sender<crate::worker::RoutedEvent>,
        sync: &copiago_device::SyncControl,
    ) -> io::Result<Self> {
        let options = DeviceRunOptions {
            sync: sync.clone(),
            phone_key: Some(key),
            language: settings.language(),
            follow_saved_language: true,
            ..Default::default()
        };
        let worker = DeviceWorker::start_routed(root.to_owned(), options, waker, dispatch.clone())?;
        let mut outgoing = ClipboardSync::new(settings.settings().clone(), 0);
        outgoing.set_epoch(sync.current(), 0);
        Ok(Self {
            key,
            settings,
            worker,
            outgoing,
            incoming_epoch: Default::default(),
            history_epoch: 0,
            connection: Default::default(),
            offer: Default::default(),
            pushes: Default::default(),
            sender: file_send::FileSender::new(waker),
        })
    }
    pub fn online(&self) -> bool {
        !self.settings.forgetting()
            && !self.worker.stopped()
            && matches!(
                self.settings.connection().phase,
                ConnectionPhase::Connected { .. }
            )
    }
}

impl Host<'_> {
    pub(super) fn phones(&self) -> impl Iterator<Item = &Phone> {
        std::iter::once(&self.phone).chain(self.peers.values())
    }
    pub(super) fn any_online(&self) -> bool {
        self.phones().any(Phone::online)
    }
    pub(super) fn online_keys(&self) -> Vec<i64> {
        let mut keys: Vec<_> = self
            .phones()
            .filter(|p| p.online())
            .map(|p| p.key)
            .collect();
        keys.sort_unstable();
        keys
    }

    // Keep existing single-session handlers scoped to their owner, including
    // during nested relay dispatch. Missing/retired identities never fall back.
    fn enter_phone(&mut self, key: i64) -> bool {
        if self.phone.key == key {
            return true;
        }
        let Some(phone) = self.peers.remove(&key) else {
            return false;
        };
        let old = std::mem::replace(&mut self.phone, phone);
        self.peers.insert(old.key, old);
        true
    }
    pub(super) fn with_phone(&mut self, key: i64, run: impl FnOnce(&mut Self)) {
        let previous = self.phone.key;
        if self.enter_phone(key) {
            self.route_depth += 1;
            run(self);
            self.enter_phone(previous);
            self.route_depth -= 1;
            if self.route_depth == 0
                && let Some(now) = self.deferred_redraw.take()
            {
                self.redraw(now);
            }
        }
    }

    pub(super) fn views(&self) -> Vec<PhoneView> {
        let mut views = Vec::new();
        for phone in self.phones() {
            let conn = phone.settings.connection();
            let Some(info) = &conn.device else { continue };
            let link = match conn.phase {
                ConnectionPhase::Connected { wireless: true } => {
                    tr!(phone.settings.language(), "无线")
                }
                ConnectionPhase::Connected { wireless: false } => "USB".into(),
                _ => tr!(phone.settings.language(), "未连接"),
            };
            let detail = if info.model.is_empty() {
                link.into_owned()
            } else {
                format!("{} · {link}", info.model)
            };
            views.push(PhoneView {
                key: phone.key,
                title: status::device_title(info).to_owned(),
                detail,
                online: phone.online(),
                file_busy: phone.file_busy(),
            });
        }
        views.sort_by_key(|v| v.key);
        let names: Vec<_> = views.iter().map(|v| v.title.clone()).collect();
        for (i, v) in views.iter_mut().enumerate() {
            if names.iter().filter(|n| *n == &v.title).count() > 1 {
                v.title = format!("{} · {}", v.title, i + 1);
            }
        }
        views
    }
    pub(super) fn route_event(&mut self, key: i64, event: DeviceEvent, now: Instant) {
        self.with_phone(key, |host| host.device_event(event, now));
        if let Some(retired) = self.retire.take() {
            self.remove_phone(retired, now);
        }
        self.clipboard_sync.connected(self.any_online());
    }

    pub(super) fn manage_phone(&mut self, key: i64, now: Instant) {
        if self.phone.settings.forgetting() || self.driver_install.is_some() {
            return;
        }
        let expanded = self.phone.settings.managing != Some(key);
        self.phone.settings.cancel_confirmation();
        let startup = self.phone.settings.startup();
        if self.enter_phone(key) {
            self.phone.settings.set_startup(startup);
            self.phone.settings.cancel_confirmation();
            self.phone.settings.managing = expanded.then_some(key);
            self.publish_update();
            self.redraw(now);
        }
    }
    fn spawn_phone(&mut self) -> io::Result<i64> {
        let key = new_phone_key();
        let state = phone_settings(&self.data_dir, key, false, self.phone.settings.startup());
        let phone = Phone::start(
            &self.data_dir,
            key,
            state,
            self.waker,
            &self.dispatch,
            &self.pause.control,
        )?;
        self.peers.insert(key, phone);
        Ok(key)
    }
    pub(super) fn add_phone(&mut self, now: Instant) {
        if self.phone.settings.forgetting() || self.driver_install.is_some() {
            return;
        }
        // Re-open a pending setup rather than creating another pairing loop.
        let existing = self
            .phones()
            .find(|p| p.settings.connection().device.is_none())
            .map(|p| p.key);
        match existing.map_or_else(|| self.spawn_phone(), Ok) {
            Ok(key) => {
                self.manage_phone(key, now);
                self.phone.settings.managing = None;
                self.navigate(Screen::Guide, now);
            }
            Err(_) => {
                self.phone
                    .settings
                    .set_notice(Some(message!("无法启动设备连接，请重试")));
                self.redraw(now);
            }
        }
    }

    fn remove_phone(&mut self, key: i64, now: Instant) {
        if key == self.phone.key {
            let next = self
                .peers
                .keys()
                .next()
                .copied()
                .or_else(|| self.spawn_phone().ok());
            let Some(next) = next else {
                self.quit = true;
                return;
            };
            self.enter_phone(next);
        }
        self.history_page.retire_phone(key);
        if let Some(phone) = self.peers.remove(&key) {
            let _ = phone.worker.shutdown();
        }
        self.phone.settings.managing = None;
        self.publish_update();
        self.navigate(
            if self.phone.settings.connection().device.is_some() {
                Screen::Settings
            } else {
                Screen::Guide
            },
            now,
        );
    }

    pub(super) fn check_workers(&mut self, now: Instant) {
        let stopped: Vec<_> = self
            .phones()
            .filter(|p| p.worker.stopped())
            .map(|p| p.key)
            .collect();
        for key in stopped {
            self.with_phone(key, |host| {
                host.file_disconnected();
                host.interrupt_broadcasts();
                host.phone.pushes.interrupt("worker_exit");
                host.phone.offer.clear();
                let mut connection = host.phone.settings.connection().clone();
                connection.phase = ConnectionPhase::Error;
                connection.detail = Some(message!("同步进程已停止，请重新打开应用"));
                host.phone.settings.set_connection(connection);
            });
        }
        self.clipboard_sync.connected(self.any_online());
        self.redraw(now);
    }
    pub(super) fn remove_all_file_history(&mut self, row: Option<HistoryRowId>) {
        let mut revoked = self.explorer.remove_history(row);
        if self
            .pending_send
            .as_ref()
            .is_some_and(|pending| match pending {
                PendingSend::Local(request) => {
                    request.origin.as_ref().is_some_and(|o| o.affected(row))
                }
                PendingSend::Received(_, origin) => origin.affected(row),
            })
        {
            self.pending_send = None;
            self.history_page.dismiss_overlay();
            revoked = true;
        }
        revoked |= self
            .lan_share
            .as_ref()
            .is_some_and(|share| share.remove_history(row));
        if revoked {
            self.report_send(message!("历史记录已变化，请重新选择文件"));
        }
        let keys: Vec<_> = self.phones().map(|p| p.key).collect();
        for key in keys {
            self.with_phone(key, |host| host.remove_file_history(row));
        }
    }

    pub(super) fn with_task(&mut self, task: u64, run: impl FnOnce(&mut Self)) {
        let owner = self.phones().find(|p| p.sender.owns(task)).map(|p| p.key);
        if let Some(key) = owner {
            self.with_phone(key, run);
        }
    }

    /// Only a checked local selection may open the recipient sheet. Keep its
    /// pinned versions intact through disconnect, QR fallback and confirmation.
    pub(super) fn prepare_files(&mut self, request: Request<HistoryRowId>) {
        let targets = self.online_keys();
        match targets.as_slice() {
            [] => self.confirm_local_request(request),
            [key] => self.with_phone(*key, |h| h.send_request(request)),
            _ => {
                let paths = &request.paths;
                let title = if let [path] = paths.as_ref() {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                } else {
                    format!(
                        "{} × {}",
                        paths.len(),
                        tr!(self.phone.settings.language(), "文件")
                    )
                };
                self.history_page.pick_recipients(title, targets);
                self.pending_send = Some(PendingSend::Local(request));
            }
        }
    }

    pub(super) fn prepare_received_file(&mut self, row: HistoryRowId) {
        let Some(entry) = self.history_page.entry(row).filter(|e| e.kind == "file") else {
            return;
        };
        // A manual send may include the source phone. Never preselect it or its peers.
        let title = String::from_utf8_lossy(&entry.preview)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        let Some(origin) = self.file_origin([row]) else {
            return;
        };
        self.history_page.pick_recipients(title, self.online_keys());
        self.pending_send = Some(PendingSend::Received(row, origin));
    }

    fn received_for_send(&self, row: HistoryRowId) -> io::Result<Request<HistoryRowId>> {
        let file = match self.history.get(row.id)? {
            Some(StoredClip::File { name, bytes }) => {
                files::restore_received(&self.data_dir, &name, &bytes)?
            }
            Some(StoredClip::Saved(file)) => return Ok(Request::from_saved(file)),
            Some(StoredClip::Received { location }) => {
                let local = self
                    .history_page
                    .entry(row)
                    .and_then(|e| e.files.first())
                    .and_then(|item| item.local.as_ref())
                    .ok_or(io::ErrorKind::NotFound)?;
                let file = files::open_received(&self.data_dir, &location)?;
                if !local.with_path(|path| path == file.path())? {
                    return Err(io::ErrorKind::NotFound.into());
                }
                file
            }
            _ => return Err(io::ErrorKind::NotFound.into()),
        };
        let path = file.path().to_owned();
        file.keep();
        Ok(Request::new(None, vec![path], Mode::Manual))
    }

    pub(super) fn confirm_recipients(&mut self) {
        let recipients = self.history_page.take_recipients();
        let Some(send) = self.pending_send.take() else {
            return;
        };
        if recipients.is_empty() {
            return;
        }
        // The confirmed keys are immutable. Never reassign a lost target.
        match send {
            PendingSend::Local(request) => {
                if !self.check_file_history(&request) {
                    return;
                }
                for key in recipients {
                    self.with_phone(key, |host| host.send_request(request.clone()));
                }
            }
            PendingSend::Received(row, origin) => {
                if !origin.current(|id| self.history_page.file_source_revision(id)) {
                    self.report_send(message!("历史记录已变化，请重新选择文件"));
                    return;
                }
                let Ok(mut request) = self.received_for_send(row) else {
                    self.report_send(message!("文件不可用或无法访问"));
                    return;
                };
                request.origin = Some(origin);
                // All targets must send the same version of the receipt.
                for key in recipients {
                    self.with_phone(key, |host| host.forward_received(request.clone()));
                }
            }
        }
    }

    pub(super) fn poll_files(&mut self, now: Instant) {
        self.poll_picker(now);
        self.poll_receive_folder(now);
        let keys: Vec<_> = self
            .phones()
            .filter(|p| p.sender.preparing())
            .map(|p| p.key)
            .collect();
        for key in keys {
            self.with_phone(key, |host| host.file_prepared(now));
        }
    }
}
