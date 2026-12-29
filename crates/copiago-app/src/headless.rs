//! Connect the Win32 main loop to the device thread for console operation.

mod files;

use std::{
    collections::HashMap,
    fmt,
    io::{self, IsTerminal, Write},
    sync::mpsc,
    time::Instant,
};

use copiago_core::{
    clip::{Clip, FileOffer},
    files::{self as file_storage, Confirmation, OfferDecision, ReceivedFile},
    paths,
    settings::Settings,
};
use copiago_device::{
    ConnState, DeviceCommand, DeviceEvent, DeviceRunOptions, FileTransferError, HostSignal,
    PasteboardError,
};
use copiago_win::clipboard::{Clipboard, PreparedFiles};
use tokio::sync::mpsc as tokio_mpsc;

use self::files::{Answer, PendingOffer};
use crate::{
    VERSION,
    clipboard::{ClipboardSync, PhoneClip, PushQueueError, PushSource, superseded},
    launch::Launch,
    pause::{Pause, SyncPause},
    window::{
        self, ConsoleControl, DesktopMessage, NetworkNotifications, PowerNotifications, Window,
        WindowEvent,
    },
    worker::DeviceWorker,
};

pub(super) fn run(launch: Launch) -> bool {
    let log = Log(Instant::now());
    match start(launch, &log) {
        Ok(()) => true,
        Err(error) => {
            log.event("fatal", format_args!("{error}"));
            false
        }
    }
}

fn start(launch: Launch, log: &Log) -> Result<(), HostError> {
    let data_dir = launch
        .data_dir(true)
        .map_err(|error| HostError::os("resolve_data_dir", error))?;
    paths::ensure_data_dir(&data_dir).map_err(|error| HostError::os("prepare_data_dir", error))?;
    copiago_core::diagnostic::init(&data_dir, VERSION);
    copiago_core::diagnostic::install_crash_hook(&data_dir, VERSION);
    if let Err(error) = file_storage::cleanup(&data_dir) {
        log.event(
            "file_cleanup_failed",
            format_args!("{}", HostError::os("cleanup_received", error)),
        );
    }
    let settings = Settings::load(&data_dir);
    let pause = SyncPause::load(&data_dir);
    let options = DeviceRunOptions {
        sync: pause.control.clone(),
        language: settings.language.resolve(),
        ..DeviceRunOptions::default()
    };

    let window = Window::new().map_err(|error| HostError::os("create_window", error))?;
    let clipboard =
        Clipboard::new(window.handle()).map_err(|_| HostError::new("listen_clipboard"))?;
    let _console = log.registration("console_control", ConsoleControl::register(&window));
    let file_answers = if io::stdin().is_terminal() {
        log.registration("file_confirmation", files::read_answers(window.waker()))
    } else {
        None
    };
    let _power = log.registration("power_notifications", PowerNotifications::register(&window));
    let _network = log.registration(
        "network_notifications",
        NetworkNotifications::register(&window),
    );
    log.event(
        "ready",
        format_args!(
            "pull={} push={} paused={}",
            settings.pull,
            settings.push,
            pause.control.current().paused()
        ),
    );

    let (dispatch, events) = mpsc::channel();
    let mut peers = HashMap::new();
    let keys =
        copiago_device::phone_keys(&data_dir).map_err(|e| HostError::os("load_phones", e))?;
    if keys.is_empty() {
        return Err(HostError::new("pair_in_desktop_first"));
    }
    for key in keys {
        let worker = DeviceWorker::start_routed(
            data_dir.clone(),
            DeviceRunOptions {
                phone_key: Some(key),
                ..options.clone()
            },
            window.waker(),
            dispatch.clone(),
        )
        .map_err(|error| HostError::os("start_device_thread", error))?;
        peers.insert(
            key,
            Peer {
                worker,
                online: false,
                incoming_epoch: Default::default(),
                outgoing: {
                    let mut outgoing = ClipboardSync::new(settings.clone(), 0);
                    outgoing.set_epoch(pause.control.current(), 0);
                    outgoing
                },
                pending_offer: PendingOffer::default(),
                target_epoch: 0,
                downloads: HashMap::new(),
            },
        );
    }
    let mut sync = ClipboardSync::new(settings, clipboard.sequence_number());
    sync.set_epoch(pause.control.current(), clipboard.sequence_number());
    let mut host = Host {
        pause,
        clipboard,
        sync,
        peers,
        events,
        file_answers,
        log,
    };
    let result = host.message_loop(&window);
    for peer in host.peers.into_values() {
        peer.worker
            .shutdown()
            .map_err(|error| HostError::os("stop_device_thread", error))?;
    }
    result?;
    log.event("stopped", format_args!(""));
    Ok(())
}

struct Host<'a> {
    pause: SyncPause,
    clipboard: Clipboard,
    sync: ClipboardSync,
    peers: HashMap<i64, Peer>,
    events: mpsc::Receiver<crate::worker::RoutedEvent>,
    file_answers: Option<mpsc::Receiver<Answer>>,
    log: &'a Log,
}
struct Peer {
    worker: DeviceWorker,
    online: bool,
    incoming_epoch: copiago_device::SyncEpoch,
    outgoing: ClipboardSync,
    pending_offer: PendingOffer,
    target_epoch: u64,
    /// Windows clipboard sequence when each requested download began.
    downloads: HashMap<u64, u32>,
}

impl Host<'_> {
    fn message_loop(&mut self, window: &Window) -> Result<(), HostError> {
        loop {
            if self.pause.policy.expired(std::time::SystemTime::now()) {
                let sequence = self.clipboard.sequence_number();
                self.pause.set(Pause::Off);
                let epoch = self.pause.control.current();
                self.sync.set_epoch(epoch, sequence);
                for peer in self.peers.values_mut() {
                    peer.outgoing.set_epoch(epoch, sequence);
                }
                self.log.event("sync_resumed", format_args!(""));
            }
            let Some(event) = window.take_event() else {
                match window::next_message(None, self.pause.policy.deadline())
                    .map_err(|error| HostError::os("get_message", error))?
                {
                    DesktopMessage::Native(message) => window::dispatch(&message),
                    DesktopMessage::Quit => break,
                    DesktopMessage::Timeout => (),
                    DesktopMessage::Activate => unreachable!(),
                }
                continue;
            };
            match event {
                WindowEvent::Clipboard => self.on_windows_clipboard(),
                WindowEvent::Device => {
                    while let Ok((key, event)) = self.events.try_recv() {
                        if let Some(mut peer) = self.peers.remove(&key) {
                            self.on_device_event(&mut peer, event);
                            self.peers.insert(key, peer);
                            self.sync.connected(self.peers.values().any(|p| p.online));
                        }
                    }
                }
                WindowEvent::Resume => {
                    window.cancel_network_timer();
                    self.signal(HostSignal::Resumed);
                }
                WindowEvent::NetworkChanged => {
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
                    for peer in self.peers.values_mut().filter(|p| p.worker.stopped()) {
                        peer.online = false;
                        peer.pending_offer.clear();
                    }
                    self.sync.connected(self.peers.values().any(|p| p.online));
                    if self.peers.values().all(|p| p.worker.stopped()) {
                        return Err(HostError::new("device_thread_exited"));
                    }
                }
                WindowEvent::Close => break,
                WindowEvent::Tray(..) | WindowEvent::Update => {}
                WindowEvent::FileAnswer => {
                    if let Some(answer) = self
                        .file_answers
                        .as_ref()
                        .and_then(|answers| answers.try_recv().ok())
                    {
                        self.on_file_answer(answer);
                    }
                }
            }
        }
        Ok(())
    }

    fn signal(&mut self, signal: HostSignal) {
        for peer in self.peers.values_mut() {
            if peer.worker.signals.try_send(signal).is_ok() {
                if signal.ends_session() {
                    self.sync.connected(false);
                    peer.online = false;
                    peer.pending_offer.clear();
                }
                let event = match signal {
                    HostSignal::Resumed => "resume",
                    HostSignal::NetworkChanged => "network_changed",
                };
                self.log.event(event, format_args!(""));
            }
        }
    }
    fn on_windows_clipboard(&mut self) {
        self.clipboard.clipboard_changed();
        let sequence = self.clipboard.sequence_number();
        if self.sync.local_copy_waiting(sequence) {
            for peer in self.peers.values_mut() {
                peer.outgoing.cancel_queued_image();
            }
        }
        if !self
            .sync
            .should_read_windows(sequence, false, std::time::Instant::now())
        {
            return;
        }
        let reading = self.sync.begin_windows_read();
        let read = match self.clipboard.read_if_current(&reading) {
            Ok(read) => read,
            Err(error) => {
                self.log
                    .event("clipboard_read_failed", format_args!("{error}"));
                return;
            }
        };
        if let copiago_win::clipboard::ClipboardRead::ImageFiles(paths) = &read.content {
            if self.sync.auto_push_images() && !read.marked {
                let images = crate::clipboard::local_images(paths)
                    .and_then(|(items, _)| crate::clipboard::normalized_images(&items));
                match images {
                    Ok(items) if reading.matches(self.clipboard.sequence_number()) => {
                        self.broadcast(
                            Clip::Images(items),
                            copiago_core::settings::SyncKind::Image,
                            PushSource::Windows,
                        );
                    }
                    Err(error) => self
                        .log
                        .event("clipboard_read_failed", format_args!("{error}")),
                    _ => {}
                }
            }
            return;
        }
        let Some((clip, kind, _)) = self.sync.read_windows(read) else {
            return;
        };
        self.broadcast(clip, kind, PushSource::Windows);
    }
    fn broadcast(
        &mut self,
        clip: Clip,
        kind: copiago_core::settings::SyncKind,
        source: PushSource,
    ) {
        let keys: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| p.online)
            .map(|(key, _)| *key)
            .collect();
        crate::clipboard::fan_out(clip, keys, None, |key, copy| {
            let peer = self.peers.get_mut(&key).unwrap();
            match peer
                .outgoing
                .queue_push(copy, None, source.clone(), &peer.worker.commands)
            {
                Ok(true) => self
                    .log
                    .event("push_queued", format_args!("kind={}", kind.as_str())),
                Ok(false) => {}
                Err(error) => {
                    let reason = match error {
                        PushQueueError::Full => "queue_full",
                        PushQueueError::Closed => "queue_closed",
                    };
                    self.log
                        .event("push_failed", format_args!("reason={reason}"));
                }
            }
        });
    }
    fn on_device_event(&mut self, peer: &mut Peer, event: DeviceEvent) {
        if event.is_observation() && !self.pause.control.current().accepts(peer.incoming_epoch) {
            return;
        }
        peer.outgoing.observe_device_event(&event);
        match event {
            DeviceEvent::SyncBoundary(epoch) => peer.incoming_epoch = epoch,
            DeviceEvent::Status(ConnState::Connected { wireless }, _) => {
                peer.online = true;
                let transport = if wireless { "wifi" } else { "usb" };
                self.log
                    .event("connected", format_args!("transport={transport}"));
            }
            DeviceEvent::Status(state, _) => {
                peer.online = false;
                peer.outgoing.allow_resend();
                peer.pending_offer.clear();
                self.log.event("status", format_args!("state={state:?}"));
            }
            DeviceEvent::Clip {
                clip,
                while_disconnected,
                observed_at,
                image_trace,
            } => {
                let sequence = self.clipboard.sequence_number();
                let shared = matches!(clip, Clip::Image { .. }) && self.sync.share_image_write();
                let (stale, outgoing) = self.sync.plan_phone_copy(
                    &clip,
                    while_disconnected,
                    observed_at,
                    !shared && !self.peers.is_empty(),
                    || self.clipboard.sequence_number(),
                );
                peer.pending_offer.clear();
                peer.outgoing.allow_resend();
                if let Some(copy) = outgoing {
                    self.broadcast(copy, crate::clipboard::clip_kind(&clip), PushSource::Relay);
                }
                self.on_phone_clipboard(clip, stale, image_trace, sequence);
            }
            DeviceEvent::FileWriteStarted(_) | DeviceEvent::WifiAttempt { .. } => {}
            DeviceEvent::FileTargetChanged(epoch) => {
                peer.target_epoch = epoch;
                peer.pending_offer.clear();
                peer.downloads.clear();
            }
            DeviceEvent::PushResult(_, Ok(())) => {
                copiago_core::diagnostic::health::synced();
                self.log.event("push_complete", format_args!(""));
            }
            DeviceEvent::PushResult(_, Err(error)) => {
                if matches!(
                    error,
                    PasteboardError::PushBusy
                        | PasteboardError::ImageGroupUnconfirmed
                        | PasteboardError::ImageCheckFailed
                        | PasteboardError::ImageSuperseded
                ) {
                    peer.outgoing.allow_resend();
                }
                self.log
                    .event("push_failed", format_args!("reason={error}"));
            }
            DeviceEvent::FileOffer(offer, _) => self.on_file_offer(peer, offer),
            DeviceEvent::UploadProgress(..) | DeviceEvent::UploadResult(..) => {}
            DeviceEvent::FileProgress(id, progress) => self.log.event(
                "file_progress",
                format_args!(
                    "id={id} bytes={} total={}",
                    progress.received_bytes, progress.total_bytes
                ),
            ),
            DeviceEvent::FileResult(id, result) => self.on_file_result(peer, id, result),
            DeviceEvent::ClipboardCleared => peer.pending_offer.clear(),
            DeviceEvent::Unsupported { .. } => {
                peer.pending_offer.clear();
                self.log.event("unsupported", format_args!(""));
            }
            DeviceEvent::RemoteClipboard => {
                peer.pending_offer.clear();
                self.log.event("remote_clipboard", format_args!(""));
            }
            DeviceEvent::ReadFailed { timed_out, .. } => {
                self.log
                    .event("pull_unreadable", format_args!("timed_out={timed_out}"));
            }
            DeviceEvent::DeviceInfo(_) => self.log.event("device_info", format_args!("")),
            DeviceEvent::DeveloperServicesMissing { wireless } => {
                let transport = if wireless { "wifi" } else { "usb" };
                self.log.event(
                    "developer_services_missing",
                    format_args!("transport={transport}"),
                );
            }
            DeviceEvent::SetupProgress(stage, _) => {
                self.log
                    .event("setup_progress", format_args!("stage={stage:?}"));
            }
            DeviceEvent::PairingPrompt(_) => self.log.event("pairing", format_args!("")),
            DeviceEvent::Error(_) => self.log.event("device_error", format_args!("")),
            DeviceEvent::ForgetResult(ok) => self.log.event("forget", format_args!("success={ok}")),
        }
    }

    fn on_file_offer(&mut self, peer: &mut Peer, offer: FileOffer) {
        peer.pending_offer.clear();
        let bytes = offer.size;
        match self.sync.decide_offer(bytes) {
            OfferDecision::Ignore => {}
            OfferDecision::TooLarge => self.log.event(
                "file_failed",
                format_args!(
                    "reason=too_large bytes={bytes} limit={}",
                    file_storage::MAX_FILE_BYTES
                ),
            ),
            OfferDecision::Receive => {
                let id = peer.pending_offer.allocate_id();
                Self::fetch_offer(
                    &self.clipboard,
                    self.log,
                    peer,
                    offer,
                    id,
                    self.sync.receive_folder(),
                    Some(self.pause.control.current()),
                );
            }
            OfferDecision::Confirm(reason) => {
                let id = peer.pending_offer.set(offer);
                let reason = match reason {
                    Confirmation::AutoSyncOff => "auto_sync_off",
                    Confirmation::UnknownSize => "unknown_size",
                    Confirmation::OverThreshold => "over_threshold",
                };
                let interactive = self.file_answers.is_some();
                self.log.event(
                    "file_waiting",
                    format_args!("id={id} bytes={bytes} reason={reason} interactive={interactive}"),
                );
                if interactive {
                    self.log.event(
                        "file_confirmation",
                        format_args!("accept {id} / ignore {id}"),
                    );
                }
            }
        }
    }

    fn on_file_answer(&mut self, answer: Answer) {
        let Some((peer, offer)) = self
            .peers
            .values_mut()
            .find_map(|p| p.pending_offer.take(answer.id).map(|o| (p, o)))
        else {
            // Logged directly: a repeated answer for a download already under way must
            // not end that download's bookkeeping.
            self.log.event(
                "file_failed",
                format_args!("reason=offer_expired id={}", answer.id),
            );
            return;
        };
        if answer.accept {
            Self::fetch_offer(
                &self.clipboard,
                self.log,
                peer,
                offer,
                answer.id,
                self.sync.receive_folder(),
                None,
            );
        } else {
            self.log
                .event("file_ignored", format_args!("id={}", answer.id));
        }
    }

    fn fetch_offer(
        clipboard: &Clipboard,
        log: &Log,
        peer: &mut Peer,
        offer: FileOffer,
        id: u64,
        folder: Option<std::path::PathBuf>,
        auto: Option<copiago_device::SyncEpoch>,
    ) {
        let bytes = offer.size;
        match peer.worker.commands.try_send(DeviceCommand::FetchOffer {
            offer,
            id,
            target: peer.target_epoch,
            folder,
            auto,
        }) {
            Ok(()) => {
                peer.downloads.insert(id, clipboard.sequence_number());
                log.event("file_requested", format_args!("id={id} bytes={bytes}"));
            }
            Err(tokio_mpsc::error::TrySendError::Full(_)) => {
                log.event("file_failed", format_args!("reason=queue_full"));
            }
            Err(tokio_mpsc::error::TrySendError::Closed(_)) => {
                log.event("file_failed", format_args!("reason=disconnected"));
            }
        }
    }

    fn on_file_result(
        &mut self,
        peer: &mut Peer,
        id: u64,
        result: Result<ReceivedFile, FileTransferError>,
    ) {
        let Some(started) = peer.downloads.remove(&id) else {
            return;
        };
        if result.as_ref().is_ok_and(ReceivedFile::is_saved) {
            self.log.event("file_saved", format_args!("id={id}"));
        }
        match result {
            // Supersession discards only managed temporary copies.
            Ok(file) if superseded(started, self.clipboard.sequence_number()) => self
                .log
                .event("file_superseded", format_args!("bytes={}", file.bytes())),
            Ok(file) => {
                let prepared = if file.is_saved() {
                    let Some(prepared) = file
                        .saved_file()
                        .cloned()
                        .and_then(|local| PreparedFiles::saved(local).ok())
                    else {
                        self.log
                            .event("file_failed", format_args!("reason=saved_file_unavailable"));
                        return;
                    };
                    prepared
                } else {
                    PreparedFiles::new(vec![file.path().to_owned()])
                };
                match self.clipboard.publish_files(prepared, started) {
                    Ok(false) => self
                        .log
                        .event("file_superseded", format_args!("bytes={}", file.bytes())),
                    Ok(true) => {
                        self.sync.mark_written(self.clipboard.sequence_number());
                        let bytes = file.bytes();
                        file.keep();
                        self.log
                            .event("file_complete", format_args!("bytes={bytes}"));
                    }
                    Err(error) => self.log.event(
                        "file_failed",
                        format_args!("reason=clipboard error={error}"),
                    ),
                }
            }
            Err(error) => {
                let reason = match error {
                    FileTransferError::OfferExpired => "offer_expired",
                    FileTransferError::TooLarge => "too_large",
                    FileTransferError::Disconnected => "disconnected",
                    _ => "transfer_failed",
                };
                self.log
                    .event("file_failed", format_args!("reason={reason} error={error}"));
            }
        }
    }

    fn on_phone_clipboard(
        &mut self,
        clip: Clip,
        while_disconnected: bool,
        mut trace: copiago_device::ImageTrace,
        sequence: u32,
    ) {
        match self.sync.receive_phone(clip, while_disconnected) {
            PhoneClip::Ignore => {}
            PhoneClip::Filtered(kind) => {
                self.log.event(
                    "pull_filtered",
                    format_args!("kind={}{trace}", kind.as_str()),
                );
            }
            PhoneClip::Hold(kind) => {
                self.log.event(
                    "pull_held",
                    format_args!(
                        "kind={} while_disconnected={while_disconnected}{trace}",
                        kind.as_str()
                    ),
                );
            }
            PhoneClip::Write(clip, kind) => {
                let result = match clip {
                    Clip::Text(text) => self.clipboard.write_text(&text).map(|_| true),
                    Clip::Image { bytes, .. } => {
                        let start = Instant::now();
                        let relay =
                            self.sync.share_image_write() && self.peers.values().any(|p| p.online);
                        let (staged, copy) = crate::clipboard::prepare_phone_image(&bytes, relay);
                        trace.prepared(start.elapsed());
                        if let Some(copy) = copy
                            && !superseded(sequence, self.clipboard.sequence_number())
                        {
                            self.broadcast(copy, kind, PushSource::Relay);
                        }
                        staged.and_then(|image| {
                            let start = Instant::now();
                            let result = self.clipboard.publish_image(image, sequence);
                            trace.published(start.elapsed());
                            result
                        })
                    }
                    Clip::Images(items) => crate::clipboard::normalized_images(&items)
                        .and_then(|pngs| copiago_win::clipboard::PreparedImages::new(&pngs))
                        .and_then(|group| self.clipboard.publish_images(group, sequence)),
                    Clip::File(_) | Clip::OutboundFile { .. } => {
                        unreachable!("the headless host only writes text and images")
                    }
                };
                match result {
                    Ok(false) => self
                        .log
                        .event("image_discarded", format_args!("reason=clipboard_changed")),
                    Ok(true) => {
                        copiago_core::diagnostic::health::synced();
                        self.sync.mark_written(self.clipboard.sequence_number());
                        self.log.event(
                            "pull_complete",
                            format_args!(
                                "kind={} while_disconnected={while_disconnected}{trace}",
                                kind.as_str()
                            ),
                        );
                    }
                    Err(error) => self.log.event(
                        "pull_failed",
                        format_args!(
                            "kind={} {}{trace}",
                            kind.as_str(),
                            error.diagnostic_fields()
                        ),
                    ),
                }
            }
        }
    }
}

struct HostError {
    action: &'static str,
    code: Option<i32>,
}

impl HostError {
    fn new(action: &'static str) -> Self {
        Self { action, code: None }
    }

    fn os(action: &'static str, error: io::Error) -> Self {
        Self {
            action,
            code: error.raw_os_error(),
        }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "action={}", self.action)?;
        if let Some(code) = self.code {
            write!(f, " os_code={code}")?;
        }
        Ok(())
    }
}

struct Log(Instant);

impl Log {
    fn event(&self, event: &str, details: fmt::Arguments<'_>) {
        copiago_core::diagnostic::event(format_args!("event={event} {details}"));
        let mut out = io::stdout().lock();
        let _ = writeln!(
            out,
            "elapsed_ms={} event={event} {details}",
            self.0.elapsed().as_millis()
        );
        let _ = out.flush();
    }

    fn registration<T>(&self, action: &'static str, result: io::Result<T>) -> Option<T> {
        match result {
            Ok(registration) => {
                self.event("registered", format_args!("action={action}"));
                Some(registration)
            }
            Err(error) => {
                self.event(
                    "registration_failed",
                    format_args!("{}", HostError::os(action, error)),
                );
                None
            }
        }
    }
}
