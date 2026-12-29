//! The CopiaGo notification-area application.

mod actions;
mod driver;
mod explorer;
mod file_send;
mod images;
mod network;
mod open_file;
mod pause;
mod phones;
mod popup;
mod receive_folder;
mod report;
mod reveal_file;
mod status;
mod sync;
mod updater;
mod watchdog;

use std::{cell::OnceCell, collections::BTreeMap, io, path::PathBuf, sync::mpsc, time::Instant};

use copiago_core::{
    DeviceInfo, diagnostic, files,
    history::History,
    i18n::{Language, Message, tr},
    paths,
};
use copiago_device::{DeviceRunOptions, HostSignal, new_phone_key, phone_dir, phone_keys};
use copiago_ui::{
    history::{HistoryPage, HistoryTarget, StatusTone},
    settings_page::{ConnectionState, SettingsOrigin, SettingsState, StartupState},
};
use copiago_win::{
    clipboard::Clipboard,
    startup,
    tray::{NotificationKind, Tray, TrayAction, TrayMenuLabels},
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;

use self::{
    driver::DriverInstall,
    phones::{Phone, phone_settings},
    popup::{Input, Models, Popup, Screen, Target},
    status::ConnectionFeedback,
    sync::{FileUi, PushTracker},
    updater::{Channel, UpdateEvent, Updater},
};
use crate::{
    VERSION,
    clipboard::ClipboardSync,
    launch::Launch,
    pause::{Pause, SyncPause},
    tray_click::{Click, TrayClicks},
    window::{
        self, DesktopMessage, NetworkNotifications, PowerNotifications, WM_APP_TRAY, Window,
        WindowEvent,
    },
    worker::DeviceWorker,
};

pub(super) fn run(launch: Launch, minimized: bool) -> bool {
    match start(launch, minimized) {
        Ok(()) => true,
        Err(error) => {
            report_error("desktop", &error);
            false
        }
    }
}

fn start(launch: Launch, minimized: bool) -> io::Result<()> {
    let data_dir = launch.data_dir(false)?;
    paths::ensure_data_dir(&data_dir)?;
    diagnostic::init(&data_dir, VERSION);
    diagnostic::install_crash_hook(&data_dir, VERSION);
    diagnostic::event(format_args!(
        "event=start mode=tray version={VERSION} {}",
        driver::system_summary()
    ));
    if let Err(error) = files::cleanup(&data_dir) {
        report_error("cleanup_received", &error);
    }

    let mut keys = phone_keys(&data_dir)?;
    let paired = !keys.is_empty();
    let key = keys.pop().unwrap_or_else(new_phone_key);
    let mut settings = phone_settings(&data_dir, key, paired, StartupState::Unavailable);
    let language = settings.language();
    if !launch.isolated
        && let Some(startup) = register("read_startup", read_startup())
    {
        settings.set_startup(startup);
    }
    let window = Window::new_gui()?;
    let clipboard = Clipboard::new(window.handle()).map_err(io::Error::other)?;
    let tray = Tray::new(
        &launch.instance,
        window.handle(),
        WM_APP_TRAY,
        menu_labels(language),
    )?;
    tray.set_notifications_enabled(settings.settings().notifications);
    let _power = register("power_notifications", PowerNotifications::register(&window));
    let _network = register(
        "network_notifications",
        NetworkNotifications::register(&window),
    );

    let pause = SyncPause::load(&data_dir);
    let (dispatch, events) = mpsc::channel();
    let waker = window.waker();
    let mut peers = BTreeMap::new();
    for other in keys {
        let state = phone_settings(&data_dir, other, true, settings.startup());
        peers.insert(
            other,
            Phone::start(&data_dir, other, state, waker, &dispatch, &pause.control)?,
        );
    }
    let phone = Phone::start(&data_dir, key, settings, waker, &dispatch, &pause.control)?;
    let channel = if launch.isolated {
        // A test instance must never replace the real installation.
        Channel::PageOnly
    } else if Launch::portable() {
        Channel::Portable
    } else {
        Channel::Installer
    };
    let updater = Updater::start(
        &data_dir,
        channel,
        phone.settings.settings().update_check,
        window.waker(),
    );
    let composition = OnceCell::new();
    let mut host = Host {
        window: &window,
        explorer: explorer::Explorer::new(launch.isolated, waker),
        history: History::new(&data_dir),
        data_dir,
        pause,
        clipboard_sync: ClipboardSync::new(
            phone.settings.settings().clone(),
            clipboard.sequence_number(),
        ),
        clipboard,
        tray,
        updater,
        quit: false,
        history_page: HistoryPage::new(language),
        phone,
        peers,
        dispatch,
        events,
        waker,
        broadcasts: Default::default(),
        share_monitored: _network.is_some() && _power.is_some(),
        lan_share: None,
        picker: None,
        folder_task: None,
        last_saved: None,
        pending_send: None,
        pending_source: None,
        retire: None,
        route_depth: 0,
        deferred_redraw: None,
        popup: Popup::new(&composition),
        driver_install: None,
        history_notice: None,
        reveal_file: reveal_file::RevealFile::new(window.waker()),
        images: images::Images::new(window.waker()),
        last_alert: None,
        copy_hide_at: None,
        hide_after_image: None,
        tray_clicks: TrayClicks::default(),
        activate: launch.activate,
        isolated: launch.isolated,
    };
    host.clipboard_sync.set_epoch(
        host.pause.control.current(),
        host.clipboard.sequence_number(),
    );
    host.report_pause_error();
    host.publish_update();
    host.publish();
    diagnostic::event(format_args!(
        "event=ready paired={paired} pc_history={} file_shortcut={} notifications={}",
        host.phone.settings.settings().pc_history,
        host.phone.settings.settings().file_shortcut,
        host.phone.settings.settings().notifications
    ));
    let monitor = watchdog::Watchdog::start();
    if !minimized || (!paired && !host.phone.settings.start_in_pc_history()) {
        let _handler = monitor.begin("startup");
        host.show(Screen::History, Instant::now(), "startup");
    }

    let result = host.message_loop(launch.instance.activation_handle(), &monitor);
    // Release desktop resources before stopping the workers.
    drop(host.lan_share);
    drop(host.clipboard);
    host.images.shutdown();
    drop(host.tray);
    drop(host.events);
    for mut phone in std::iter::once(host.phone).chain(host.peers.into_values()) {
        phone.sender.cancel("shutdown");
        phone.pushes.interrupt("shutdown");
        phone.worker.shutdown()?;
    }
    result?;
    diagnostic::event(format_args!("event=stopped"));
    Ok(())
}

struct Host<'a> {
    window: &'a Window,
    explorer: explorer::Explorer,
    data_dir: PathBuf,
    pause: SyncPause,
    clipboard: Clipboard,
    clipboard_sync: ClipboardSync,
    tray: Tray,
    updater: Updater,
    quit: bool,
    phone: Phone,
    peers: BTreeMap<i64, Phone>,
    dispatch: mpsc::Sender<crate::worker::RoutedEvent>,
    events: mpsc::Receiver<crate::worker::RoutedEvent>,
    waker: window::WindowWaker,
    pending_send: Option<phones::PendingSend>,
    broadcasts: sync::Broadcasts,
    share_monitored: bool,
    lan_share: Option<file_send::Share>,
    picker: Option<file_send::Picker>,
    folder_task: Option<receive_folder::FolderTask>,
    last_saved: Option<files::local::LocalFile>,
    pending_source: Option<i64>,
    retire: Option<i64>,
    route_depth: usize,
    deferred_redraw: Option<Instant>,
    history: History,
    history_page: HistoryPage,

    popup: Popup<'a>,

    reveal_file: reveal_file::RevealFile,
    images: images::Images,
    driver_install: Option<DriverInstall>,
    history_notice: Option<(Message, StatusTone)>,
    last_alert: Option<Message>,
    copy_hide_at: Option<Instant>,
    hide_after_image: Option<copiago_ui::history::HistoryRowId>,
    tray_clicks: TrayClicks,
    activate: bool,
    isolated: bool,
}

impl Host<'_> {
    fn message_loop(
        &mut self,
        activation: windows_sys::Win32::Foundation::HANDLE,
        monitor: &watchdog::Watchdog,
    ) -> io::Result<()> {
        let window = self.window;
        loop {
            if self.quit {
                // The installer is replacing this executable, or the user is about to
                // replace the portable files.
                diagnostic::event(format_args!("event=update_exit"));
                break;
            }
            let now = Instant::now();
            {
                let _handler = monitor.begin("tick");
                self.tick(now);
            }
            if let Some(event) = window.take_event() {
                let _handler = monitor.begin(match event {
                    WindowEvent::Tray(..) => "tray",
                    WindowEvent::Clipboard => "clipboard",
                    WindowEvent::Device => "device",
                    _ => "other",
                });
                match event {
                    WindowEvent::Tray(TrayAction::Exit, _) | WindowEvent::Close => break,
                    WindowEvent::Tray(action, time) => self.tray_action(action, time, now),
                    WindowEvent::Clipboard => self.on_windows_copy(now),
                    WindowEvent::Device => {
                        let mut changed = false;
                        while let Ok((key, event)) = self.events.try_recv() {
                            self.route_event(key, event, now);
                            changed = true;
                        }
                        if changed {
                            self.redraw(now);
                        }
                    }
                    WindowEvent::Resume => {
                        self.stop_lan_share();
                        window.cancel_network_timer();
                        self.signal(HostSignal::Resumed);
                    }
                    WindowEvent::NetworkChanged => {
                        self.stop_lan_share();
                        if !window.debounce_network_change() {
                            self.signal(HostSignal::NetworkChanged);
                        }
                    }
                    WindowEvent::NetworkSettled => {
                        if window.cancel_network_timer() {
                            self.signal(HostSignal::NetworkChanged);
                        }
                    }
                    WindowEvent::WorkerExited => {
                        self.check_workers(now);
                    }
                    WindowEvent::Update => self.update_event(now),
                    WindowEvent::FileAnswer => self.poll_files(now),
                }
                continue;
            }

            match window::next_message(Some(activation), self.deadline())? {
                DesktopMessage::Activate => {
                    let _handler = monitor.begin("instance");
                    self.show(Screen::History, Instant::now(), "instance")
                }
                DesktopMessage::Quit => break,
                DesktopMessage::Timeout => {}
                DesktopMessage::Native(message) => {
                    let now = Instant::now();
                    let _handler =
                        (!self.tray.is_menu_message(&message)).then(|| monitor.begin("input"));
                    let result = self.popup.handle(
                        &message,
                        Models {
                            history: &self.history_page,
                            settings: &self.phone.settings,
                        },
                        now,
                    );
                    match result {
                        Ok(Input::Dispatch) => window::dispatch(&message),
                        Ok(Input::Target(target)) => self.activate_target(target, now),
                        Ok(Input::MoveSelection(step)) => self.move_selection(step, now),
                        Ok(Input::Handled) => {
                            if !self.popup.visible() {
                                self.cancel_popup_confirmations();
                            }
                        }
                        Err(error) => self.render_failed(error),
                    }
                }
            }
        }
        Ok(())
    }

    fn tray_action(&mut self, action: TrayAction, time: u32, now: Instant) {
        match action {
            TrayAction::IconPress | TrayAction::TogglePopup => {
                // SAFETY: This reads the current user's mouse setting without any pointers.
                let interval = unsafe { GetDoubleClickTime() };
                let visible = self.popup.visible();
                let click = if action == TrayAction::IconPress {
                    self.tray_clicks.press(time, visible, interval)
                } else {
                    self.tray_clicks.select(time, visible, interval)
                };
                self.apply_tray_click(click, now);
            }
            TrayAction::OpenHistory => self.show(Screen::History, now, "tray"),
            TrayAction::Pause15 => {
                self.set_pause(Pause::timed(std::time::SystemTime::now(), 15), now)
            }
            TrayAction::PauseHour => {
                self.set_pause(Pause::timed(std::time::SystemTime::now(), 60), now)
            }
            TrayAction::PauseManual => self.set_pause(Pause::Manual, now),
            TrayAction::Resume => self.set_pause(Pause::Off, now),
            TrayAction::OpenSettings => self.show(Screen::Settings, now, "tray"),
            TrayAction::UseLatest => {
                if let Some(key) = self.pending_source {
                    self.with_phone(key, |h| h.use_latest());
                }
                self.redraw(now);
            }
            TrayAction::Exit => unreachable!("handled by the message loop"),
        }
    }

    fn apply_tray_click(&mut self, click: Click, now: Instant) {
        match click {
            Click::Open => self.show(Screen::History, now, "tray"),
            Click::Close => self.close_popup(now),
            Click::Reactivate => {
                // Explorer can take focus during a double-click. Cancel its pending
                // dismissal without rebuilding the page or resetting the selection.
                self.copy_hide_at = None;
                self.hide_after_image = None;
                if let Err(error) = self.popup.reactivate(self.activate) {
                    self.render_failed(error);
                } else {
                    diagnostic::event(format_args!("event=popup_reactivated source=tray"));
                }
            }
            Click::Ignore => {}
        }
    }

    fn show(&mut self, screen: Screen, now: Instant, source: &'static str) {
        diagnostic::context::mark(diagnostic::context::Step::Show);
        let screen = match screen {
            Screen::History if self.phone.settings.start_in_pc_history() => {
                if !self.history_page.local_only() {
                    self.history_page.open_pc_history();
                }
                Screen::History
            }
            Screen::History
                if !self.any_online() && self.phone.settings.connection().show_guide() =>
            {
                Screen::Guide
            }
            Screen::Settings => {
                self.phone.settings.settings_origin = SettingsOrigin::Tray;
                Screen::Settings
            }
            _ => screen,
        };
        self.cancel_popup_confirmations();
        self.history_page.reset_for_show();
        self.refresh_entries();
        if screen == Screen::Guide
            && self.driver_install.is_none()
            && self.phone.settings.connection().device.is_none()
        {
            let mut connection = self.phone.settings.connection().clone();
            let driver = driver::detect();
            // A port can listen while enumeration fails. Keep that diagnosis
            // until a connection succeeds or an explicit repair is verified.
            if !matches!(
                connection.driver,
                copiago_ui::settings_page::DriverState::Failed
                    | copiago_ui::settings_page::DriverState::ServiceUnavailable
                    | copiago_ui::settings_page::DriverState::UsbDriver
                    | copiago_ui::settings_page::DriverState::AppleDevicesApp
            ) {
                connection.driver = driver;
                self.phone.settings.set_connection(connection);
            }
        }
        self.publish();
        let result = self.popup.show(
            &self.tray,
            screen,
            self.activate,
            Models {
                history: &self.history_page,
                settings: &self.phone.settings,
            },
            now,
        );
        if let Err(error) = result {
            self.render_failed(error);
        } else {
            let page = match screen {
                Screen::History => "history",
                Screen::Settings => "settings",
                Screen::Guide => "pairing",
            };
            diagnostic::event(format_args!(
                "event=popup_shown page={page} source={source} duration_ms={}",
                now.elapsed().as_millis()
            ));
        }
    }

    fn navigate(&mut self, screen: Screen, now: Instant) {
        if screen == Screen::Settings {
            self.phone.settings.settings_origin = match self.popup.screen() {
                Screen::Guide => SettingsOrigin::Guide,
                Screen::History => SettingsOrigin::History,
                Screen::Settings => return,
            };
        }
        self.cancel_popup_confirmations();
        self.publish();
        let result = self.popup.navigate(
            screen,
            Models {
                history: &self.history_page,
                settings: &self.phone.settings,
            },
            now,
        );
        if let Err(error) = result {
            self.render_failed(error);
        }
    }

    fn move_selection(&mut self, step: isize, now: Instant) {
        self.history_page.move_selection(step);
        self.redraw(now);
        if self.popup.visible()
            && let Some(id) = self.history_page.selected()
        {
            let target = Target::History(HistoryTarget::Row(id));
            let result = self.popup.focus(target).and_then(|()| {
                self.popup.reveal(
                    target,
                    Models {
                        history: &self.history_page,
                        settings: &self.phone.settings,
                    },
                    now,
                )
            });
            if let Err(error) = result {
                self.render_failed(error);
            }
        }
    }

    fn cancel_popup_confirmations(&mut self) {
        self.phone.settings.cancel_confirmation();
        self.history_page.cancel_confirmation();
        self.history_page.dismiss_overlay();
        self.pending_send = None;
        self.copy_hide_at = None;
        self.hide_after_image = None;
    }

    fn close_popup(&mut self, now: Instant) {
        diagnostic::event(format_args!("event=popup_close reason=action"));
        self.cancel_popup_confirmations();
        if let Err(error) = self.popup.close(now) {
            self.render_failed(error);
        }
    }

    fn redraw(&mut self, now: Instant) {
        if self.route_depth > 0 {
            self.deferred_redraw = Some(now);
            return;
        }
        self.publish();
        let result = self.popup.render(
            Models {
                history: &self.history_page,
                settings: &self.phone.settings,
            },
            now,
        );
        if let Err(error) = result {
            self.render_failed(error);
        }
    }

    fn render_failed(&mut self, error: windows::core::Error) {
        diagnostic::event(format_args!("event=ui_error code={:#010x}", error.code().0));
        self.popup.hide();
        self.cancel_popup_confirmations();
    }

    fn deadline(&self) -> Option<Instant> {
        [
            self.popup.deadline(),
            self.pause.policy.deadline(),
            (self.picker.is_some()
                || self.folder_task.is_some()
                || self.phones().any(|p| p.sender.preparing())
                || self.reveal_file.pending()
                || self.images.pending())
            .then(|| Instant::now() + std::time::Duration::from_millis(250)),
            self.phone.settings.confirmation_deadline(),
            self.history_page.clear_deadline(),
            // The disconnect banner appears after a grace period, without another event.
            self.popup
                .visible()
                .then(|| self.history_page.banner_deadline(Instant::now()))
                .flatten(),
            self.copy_hide_at,
            self.phones()
                .filter_map(|p| p.connection.deadline(p.settings.connection().phase))
                .min(),
            self.driver_install.as_ref().map(DriverInstall::deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn tick(&mut self, now: Instant) {
        self.poll_explorer(now);
        if self.pause.policy.expired(std::time::SystemTime::now()) {
            self.set_pause(Pause::Off, now);
        }
        // Also drain after a lost wakeup or a disconnected preparation thread.
        if self.picker.is_some()
            || self.folder_task.is_some()
            || self.phones().any(|p| p.sender.preparing())
        {
            self.poll_files(now);
        }
        let mut changed = self.poll_images(now)
            | self.phone.settings.expire_confirmation(now)
            | self.history_page.expire_confirmation(now)
            | (self.popup.visible() && self.history_page.banner_changed(now))
            | self.connection_tick(now);
        for key in self.peers.keys().copied().collect::<Vec<_>>() {
            self.with_phone(key, |h| changed |= h.connection_tick(now));
        }
        if let Some(reveal_file::ShellNotice(notice, target)) = self.reveal_file.poll() {
            if let Some(target) = target {
                self.history_page.file_unavailable(target);
            }
            self.set_status(notice, StatusTone::Warning);
            changed = true;
        }
        if let Some((state, notice)) = self.driver_install.as_mut().and_then(|job| job.poll(now)) {
            if state == copiago_ui::settings_page::DriverState::Installing {
                self.phone.settings.set_notice(Some(notice));
            } else {
                self.driver_install = None;
                self.set_driver_result(state, notice);
            }
            changed = true;
        }
        if self.copy_hide_at.is_some_and(|deadline| now >= deadline) {
            self.copy_hide_at = None;
            if self.popup.preview_row().is_none() {
                self.close_popup(now);
            }
        }
        if changed {
            self.redraw(now);
        }
        let was_closing = self.popup.closing_until().is_some();
        let result = self.popup.tick(
            Models {
                history: &self.history_page,
                settings: &self.phone.settings,
            },
            now,
        );
        if let Err(error) = result {
            self.render_failed(error);
        }
        if self.popup.update_hover(&mut self.history_page, now) && self.popup.visible() {
            self.redraw(now);
        }
        if was_closing && self.popup.closing_until().is_none() {
            diagnostic::event(format_args!("event=popup_hidden"));
            release_memory();
        }
    }

    fn signal(&mut self, signal: HostSignal) {
        for peer in self.peers.values() {
            let _ = peer.worker.signals.try_send(signal);
        }
        if self.phone.worker.signals.try_send(signal).is_ok() {
            if signal.ends_session() {
                self.clipboard_sync.connected(false);
            }
            diagnostic::event(format_args!("event=host_signal signal={signal:?}"));
        }
    }

    fn show_feedback(&mut self, message: &Message) {
        if let Err(error) = self
            .popup
            .feedback(&message.render(self.history_page.language()))
        {
            diagnostic::event(format_args!(
                "event=feedback_error code={:#010x}",
                error.code().0
            ));
        }
    }

    /// Records the latest notice for the tray tooltip. Warnings also appear
    /// as tips in the panel's stream; other notices are already visible there
    /// as connection tips, new entries or file cards.
    fn set_status(&mut self, message: Message, tone: StatusTone) {
        if tone == StatusTone::Warning {
            self.history_page
                .notice(message.clone(), copiago_ui::stream::Tone::Warning);
        }
        self.history_notice = Some((message, tone));
    }

    /// Explains in the stream why something the user copied was not synced.
    fn explain(&mut self, message: Message) {
        self.history_page
            .notice(message.clone(), copiago_ui::stream::Tone::Info);
        self.history_notice = Some((message, StatusTone::Muted));
    }

    fn notify(&mut self, message: &Message, alert: bool, kind: NotificationKind) {
        if (alert && self.last_alert.as_ref() == Some(message)) || (self.isolated && !self.activate)
        {
            return;
        }
        if alert {
            self.last_alert = Some(message.clone());
        }
        self.tray
            .notify(&message.render(self.phone.settings.language()), kind);
    }

    /// An app or shortcut check, the Save As dialog or a download made progress.
    fn update_event(&mut self, now: Instant) {
        let event = self.updater.poll();
        self.publish_update();
        match event {
            Some(UpdateEvent::DialogClosed) => {
                // The dialog took focus and dismissed the popup; bring the card back.
                self.show(Screen::Settings, now, "update_dialog");
                return;
            }
            Some(UpdateEvent::Finished(notice)) if !self.popup.visible() => {
                self.notify(&notice, false, NotificationKind::Standard);
            }
            _ => {}
        }
        self.redraw(now);
    }

    fn publish_update(&mut self) {
        let id = self.updater.shortcut.id();
        self.history_page.set_shortcut_id(id);
        self.phone.settings.shortcut_id = id;
        self.phone.settings.shortcut_offer = self.updater.shortcut.offer();
        let update = self.updater.state();
        self.history_page.set_update(update.as_ref());
        self.phone.settings.set_update(update);
    }
}

fn menu_labels(language: Language) -> TrayMenuLabels<'static> {
    let label = |source: &'static str| match tr!(language, source) {
        std::borrow::Cow::Borrowed(label) => label,
        std::borrow::Cow::Owned(_) => unreachable!("menu labels do not use substitution"),
    };
    TrayMenuLabels {
        history: label("剪贴板历史"),
        use_latest: label("使用 iPhone 上最新复制的内容"),
        pause_15: label("暂停 15 分钟"),
        pause_hour: label("暂停 1 小时"),
        pause_manual: label("暂停直到手动恢复"),
        resume: label("立即恢复"),
        settings: label("连接与设置"),
        exit: label("退出"),
    }
}

fn read_startup() -> io::Result<StartupState> {
    startup::startup_enabled().map(|enabled| StartupState::Available { enabled })
}

fn register<T>(action: &'static str, result: io::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            report_error(action, &error);
            None
        }
    }
}

pub(super) fn report_error(action: &'static str, error: &io::Error) {
    diagnostic::event(format_args!(
        "event=host_error action={action} os_code={:?} kind={:?}",
        error.raw_os_error(),
        error.kind()
    ));
}

/// Hand memory used by the panel back to Windows once it is hidden. Rendering and image
/// decoding leave freed heap blocks committed, and the tray then sits on pages it no longer
/// needs. Both calls are advisory; failures change nothing.
fn release_memory() {
    use windows_sys::Win32::System::{
        Memory::{GetProcessHeap, HeapCompact},
        Threading::{GetCurrentProcess, SetProcessWorkingSetSize},
    };
    // SAFETY: The process heap and current-process pseudo handle are always valid. Passing
    // usize::MAX for both sizes asks Windows to trim the working set.
    unsafe {
        HeapCompact(GetProcessHeap(), 0);
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}
