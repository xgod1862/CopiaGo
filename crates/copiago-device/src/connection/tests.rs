use std::{cell::RefCell, collections::VecDeque, path::PathBuf};

use copiago_core::clip::Clip;
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, timeout},
};

use super::*;

const PHONE: &str = "paired";
const OTHER: &str = "other";
const USB_ID: u32 = 7;
const OFFLINE: Failure = Failure::Wifi(WifiProbeError::NoEndpoint);
const USB_MODE: Failure = Failure::Usb(UsbProbeError::DeveloperModeRequired);
const INSTALL: Failure = Failure::setup(DdiStage::Install);
const SIGN: Failure = Failure::setup(DdiStage::Sign);
const DOWNLOAD: Failure = Failure::setup(DdiStage::Download);

#[derive(Clone, Copy)]
enum Session {
    Failure(Failure),
    Connected,
    DropWifi,
    SlowPull,
    SlowSet,
}

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Scan,
    RenewTrust(String),
    UsbList,
    Reveal(String, u32),
    Pair,
    Forget,
    Attempt(Transport),
}

#[derive(Clone, Copy)]
enum Pairing {
    Success,
    Failure(PairingError),
}

struct FakePhone {
    scan_idle: Duration,
    usb_offline: bool,
    renew_result: Cell<Result<(), PairingError>>,
    record: Cell<Result<&'static str, WifiProbeError>>,
    attached: Cell<Option<&'static str>>,
    sessions: RefCell<VecDeque<Session>>,
    calls: RefCell<Vec<(Instant, Call)>>,
    pairings: RefCell<VecDeque<Pairing>>,
    request_started: Notify,
    release_request: Notify,
    pushed: RefCell<Vec<Clip>>,
}

impl FakePhone {
    fn new(attached: Option<&'static str>, sessions: impl IntoIterator<Item = Session>) -> Self {
        Self {
            scan_idle: Duration::ZERO,
            usb_offline: false,
            renew_result: Cell::new(Ok(())),
            record: Cell::new(Ok(PHONE)),
            attached: Cell::new(attached),
            sessions: RefCell::new(sessions.into_iter().collect()),
            calls: RefCell::new(Vec::new()),
            pairings: RefCell::new(VecDeque::new()),
            request_started: Notify::new(),
            release_request: Notify::new(),
            pushed: RefCell::new(Vec::new()),
        }
    }

    fn record_call(&self, call: Call) {
        self.calls.borrow_mut().push((Instant::now(), call));
    }

    async fn pause_request(&self) {
        self.request_started.notify_one();
        self.release_request.notified().await;
    }

    fn attempts(&self) -> Vec<Transport> {
        self.calls
            .borrow()
            .iter()
            .filter_map(|(_, call)| match call {
                Call::Attempt(transport) => Some(*transport),
                _ => None,
            })
            .collect()
    }
}

impl Backend for FakePhone {
    fn wifi_scan_idle(&self) -> Duration {
        self.scan_idle
    }

    fn paired_device(&self) -> Result<PairedDevice, WifiProbeError> {
        self.record_call(Call::Scan);
        self.record.get().map(record)
    }

    async fn pair(
        &self,
        prompt: impl Fn(Message) -> ControlFlow<()>,
    ) -> Result<DeviceInfo, PairingError> {
        self.record_call(Call::Pair);
        if prompt(message!(
            "正在等待 iPhone 信任此电脑。请解锁手机，按提示点「信任」并输入锁屏密码。"
        ))
        .is_break()
        {
            return Err(PairingError::Stopped);
        }
        let result = self
            .pairings
            .borrow_mut()
            .pop_front()
            .expect("extra pairing");
        match result {
            Pairing::Success => {
                self.record.set(Ok(PHONE));
                Ok(DeviceInfo {
                    model: "iPhone".into(),
                    ..DeviceInfo::default()
                })
            }
            Pairing::Failure(error) => Err(error),
        }
    }

    fn forget(&self) -> std::io::Result<()> {
        self.record_call(Call::Forget);
        self.record.set(Err(WifiProbeError::NoPairingRecord));
        Ok(())
    }

    async fn usb_id(&self, device: &PairedDevice) -> Result<Option<u32>, UsbProbeError> {
        self.record_call(Call::UsbList);
        if self.usb_offline {
            return Err(UsbProbeError::Usbmuxd);
        }
        Ok((self.attached.get() == Some(device.serial.as_str())).then_some(USB_ID))
    }

    async fn renew_usb_trust(&self, device: &PairedDevice) -> Result<(), PairingError> {
        self.record_call(Call::RenewTrust(device.serial.clone()));
        self.renew_result.get()
    }

    async fn reveal_developer_menu(
        &self,
        device: &PairedDevice,
        id: u32,
    ) -> Result<(), UsbProbeError> {
        self.record_call(Call::Reveal(device.serial.clone(), id));
        Ok(())
    }

    async fn session(
        &self,
        _device: &PairedDevice,
        transport: Transport,
        _clipboard: &mut PasteboardState,
        commands: &ClipboardQueue,
        emit: impl Fn(DeviceEvent) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.record_call(Call::Attempt(transport));
        let session = self
            .sessions
            .borrow_mut()
            .pop_front()
            .expect("extra connection");
        match session {
            Session::Failure(error) => Err(error),
            Session::Connected | Session::DropWifi | Session::SlowPull | Session::SlowSet => {
                let connected = ConnState::Connected {
                    wireless: transport == Transport::Wifi,
                };
                if emit(DeviceEvent::Status(connected, message!(""))).is_break() {
                    return Ok(());
                }
                if matches!(session, Session::DropWifi) {
                    return Err(Failure::Session);
                }
                if matches!(session, Session::Connected) {
                    return pending().await;
                }
                if matches!(session, Session::SlowPull) {
                    self.pause_request().await;
                }
                let mut slow_set = matches!(session, Session::SlowSet);
                loop {
                    let reply = match commands.recv(false).await {
                        DeviceCommand::Push(clip, id) => {
                            self.pushed.borrow_mut().push(clip);
                            if std::mem::take(&mut slow_set) {
                                self.pause_request().await;
                            }
                            DeviceEvent::PushResult(id, Ok(()))
                        }
                        _ => unreachable!("a clipboard queue only contains clipboard commands"),
                    };
                    if emit(reply).is_break() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

fn record(serial: &str) -> PairedDevice {
    PairedDevice {
        serial: serial.into(),
        path: PathBuf::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn queued_file_offer_cannot_follow_a_target_change() {
    let session = ActiveSession {
        target_epoch: 1,
        transport: Transport::Wifi,
        network_intact: &|| true,
        ready: Cell::new(true),
        outstanding_pushes: RefCell::default(),
        outstanding_file: Cell::new(None),
        outstanding_upload: Cell::new(None),
        commands: ClipboardQueue::new(MAX_QUEUED_PUSH_BYTES),
    };
    let offer = FileOffer {
        name: "a.txt".into(),
        uti: "public.text".into(),
        size: 1,
        data: Some(vec![42]),
        change: None,
    };
    assert_eq!(
        session.queue_file(offer.clone(), 7, 0, None, None),
        Err(FileTransferError::Disconnected)
    );
    let folder = std::path::PathBuf::from(r"D:\手机 文件");
    let sync = crate::SyncControl::default();
    let epoch = sync.current();
    assert_eq!(
        session.queue_file(offer, 8, 1, Some(folder.clone()), Some(epoch)),
        Ok(())
    );
    sync.set_paused(true);
    assert!(matches!(
        session.commands.recv(false).await,
        DeviceCommand::FetchOffer { id: 8, target: 1, folder: Some(path), auto: Some(original), .. } if path == folder && original == epoch && !sync.current().accepts(original)
    ));
}

#[tokio::test(start_paused = true)]
async fn queued_cancellation_is_observed_before_rejecting_the_next_upload_as_busy() {
    let (tx, mut commands) = mpsc::channel(2);
    let mut inputs = rig(&mut commands, (), None);
    let active = ActiveSession {
        target_epoch: 0,
        transport: Transport::Wifi,
        network_intact: &|| true,
        ready: Cell::new(true),
        outstanding_pushes: RefCell::default(),
        outstanding_file: Cell::new(None),
        outstanding_upload: Cell::new(Some(1)),
        commands: ClipboardQueue::new(MAX_QUEUED_PUSH_BYTES),
    };
    let (stop, cancelled) = tokio::sync::oneshot::channel::<()>();
    let (_next_stop, cancel) = tokio::sync::oneshot::channel();
    let upload = crate::Upload {
        target_epoch: 0,
        source: crate::UploadSource::Single {
            file: std::fs::File::open(std::env::current_exe().unwrap()).unwrap(),
            name: "test".into(),
            size: 1,
            receipt: None,
        },
        cancel,
    };
    drop(stop);
    tx.try_send(DeviceCommand::Upload(upload, 2)).unwrap();
    let session = async {
        let _ = cancelled.await;
        active.outstanding_upload.set(None);
        assert!(matches!(
            active.commands.recv(false).await,
            DeviceCommand::Upload(_, 2)
        ));
    };
    let result = inputs
        .drive(session, Phase::Session(&active), &|_| {
            panic!("unexpected busy reply")
        })
        .await;
    assert!(result.is_ok());
}

#[test]
fn device_future_does_not_inline_large_session_buffers() {
    let (_tx, mut rx) = mpsc::channel(1);
    let worker = run_device(
        Path::new("."),
        DeviceRunOptions::default(),
        &mut rx,
        (),
        |_| ControlFlow::Continue(()),
    );
    let bytes = std::mem::size_of_val(&worker);
    assert!(bytes < 64 * 1024, "inlined device future: {bytes} bytes");
}

#[tokio::test(start_paused = true)]
async fn wifi_drop_retries_early_once_then_backs_off_until_reconnected() {
    let phone = FakePhone::new(
        None,
        [
            Session::DropWifi,
            Session::Failure(Failure::Wifi(WifiProbeError::CreateListener)),
            Session::Failure(OFFLINE),
            Session::Connected,
        ],
    );
    let (_tx, mut commands) = mpsc::channel(1);
    let mut inputs = rig(&mut commands, (), None);
    let start = Instant::now();
    let ready = Cell::new(0);
    run(&phone, &mut inputs, &|event| {
        if matches!(
            event,
            DeviceEvent::Status(ConnState::Connected { wireless: true }, _)
        ) {
            ready.set(ready.get() + 1);
            if ready.get() == 2 {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    })
    .await;
    let times: Vec<_> = phone
        .calls
        .borrow()
        .iter()
        .filter_map(|(time, call)| {
            (*call == Call::Attempt(Transport::Wifi)).then_some((*time - start).as_millis())
        })
        .collect();
    assert_eq!(times, [0, 1000, 5000, 9000]);
    assert!(phone.pushed.borrow().is_empty());
}

#[tokio::test(start_paused = true)]
async fn only_post_failure_scan_time_counts_towards_handshake_retry_delay() {
    for (idle_ms, backoff_ms, usb_offline) in [
        (0, 4000, false),
        (1500, 2500, false),
        (4900, 250, false),
        (4900, 250, true),
    ] {
        let mut phone = FakePhone::new(
            None,
            [
                Session::Failure(Failure::Wifi(WifiProbeError::PairVerify)),
                Session::Connected,
            ],
        );
        phone.scan_idle = Duration::from_millis(idle_ms);
        phone.usb_offline = usb_offline;
        let (_tx, mut commands) = mpsc::channel(1);
        let mut inputs = rig(&mut commands, (), None);
        let start = Instant::now();
        run(&phone, &mut inputs, &|event| {
            if matches!(event, DeviceEvent::Status(ConnState::Connected { .. }, _)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .await;
        assert_eq!(phone.attempts(), [Transport::Wifi, Transport::Wifi]);
        assert_eq!(start.elapsed(), Duration::from_millis(backoff_ms));
    }
}

#[tokio::test(start_paused = true)]
async fn connection_policy_by_failure_stage() {
    use Session::{Connected, Failure as F};
    use Transport::{Usb, Wifi};

    let wifi_ready = ConnState::Connected { wireless: true };
    let usb_ready = ConnState::Connected { wireless: false };
    let cases = [
        (
            "Wi-Fi even with a cable",
            Some(PHONE),
            Connected,
            None,
            wifi_ready,
            None,
        ),
        (
            "same-device fallback",
            Some(PHONE),
            F(OFFLINE),
            Some(Connected),
            usb_ready,
            None,
        ),
        (
            "unrelated USB phone",
            Some(OTHER),
            F(OFFLINE),
            None,
            ConnState::Waiting,
            Some(OFFLINE),
        ),
        (
            "download skips USB",
            Some(PHONE),
            F(DOWNLOAD),
            None,
            ConnState::Hold,
            Some(DOWNLOAD),
        ),
        (
            "signing skips USB",
            Some(PHONE),
            F(SIGN),
            None,
            ConnState::Hold,
            Some(SIGN),
        ),
        (
            "install permits USB",
            Some(PHONE),
            F(INSTALL),
            Some(Connected),
            usb_ready,
            None,
        ),
        (
            "USB preserves install",
            Some(PHONE),
            F(INSTALL),
            Some(F(Failure::Session)),
            ConnState::Hold,
            Some(INSTALL),
        ),
        (
            "USB developer mode wins",
            Some(PHONE),
            F(INSTALL),
            Some(F(USB_MODE)),
            ConnState::Developer,
            Some(USB_MODE),
        ),
        (
            "Wi-Fi detects Developer Mode before the USB tunnel is available",
            Some(PHONE),
            F(Failure::DeveloperModeRequired),
            None,
            ConnState::Developer,
            Some(Failure::DeveloperModeRequired),
        ),
        (
            "do not reveal the menu on another USB phone",
            Some(OTHER),
            F(Failure::DeveloperModeRequired),
            None,
            ConnState::Hold,
            Some(Failure::DeveloperModeOffline),
        ),
        (
            "USB setup error wins",
            Some(PHONE),
            F(INSTALL),
            Some(F(SIGN)),
            ConnState::Hold,
            Some(SIGN),
        ),
    ];
    for (name, attached, wifi, usb, expected, message_from) in cases {
        let phone = FakePhone::new(attached, std::iter::once(wifi).chain(usb));
        let (_send, mut commands) = mpsc::channel(8);
        let mut inputs = Inputs {
            commands: &mut commands,
            signals: Some(()),
            detached: None,
        };
        let seen = Cell::new(false);
        run(&phone, &mut inputs, &|event| {
            if let DeviceEvent::Status(state, text) = event
                && state != ConnState::Connecting
            {
                assert_eq!(state, expected, "{name}");
                if let Some(failure) = message_from {
                    assert_eq!(text, failure.wait(false).message, "{name}");
                }
                seen.set(true);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        })
        .await;
        assert!(seen.get(), "{name}");
        let mut expected_attempts = vec![Wifi];
        if usb.is_some() {
            expected_attempts.push(Usb(USB_ID));
        }
        assert_eq!(phone.attempts(), expected_attempts, "{name}");
        // The cable is checked before Wi-Fi so a silent Wi-Fi side can be skipped quickly.
        let calls = phone.calls.borrow();
        let lookup = calls.iter().position(|(_, call)| *call == Call::UsbList);
        let first_attempt = calls
            .iter()
            .position(|(_, call)| matches!(call, Call::Attempt(_)));
        assert!(lookup.is_some() && lookup < first_attempt, "{name}");
        let reveals: Vec<_> = calls
            .iter()
            .filter_map(|(_, call)| match call {
                Call::Reveal(serial, id) => Some((serial.clone(), *id)),
                _ => None,
            })
            .collect();
        let expected_reveals = if expected == ConnState::Developer {
            vec![(PHONE.to_owned(), USB_ID)]
        } else {
            vec![]
        };
        assert_eq!(reveals, expected_reveals, "{name}");
    }
}

fn rig<S: HostSignals>(
    commands: &mut mpsc::Receiver<DeviceCommand>,
    signals: S,
    detached: Option<mpsc::Receiver<u32>>,
) -> Inputs<'_, S> {
    Inputs {
        commands,
        signals: Some(signals),
        detached,
    }
}

async fn status(events: &mut mpsc::UnboundedReceiver<ConnState>, expected: ConnState) {
    let actual = timeout(Duration::from_secs(6), events.recv())
        .await
        .unwrap();
    assert_eq!(actual, Some(expected));
}

fn collect_status(
    events: mpsc::UnboundedSender<ConnState>,
) -> impl Fn(DeviceEvent) -> ControlFlow<()> {
    move |event| {
        if let DeviceEvent::Status(state, _) = event {
            events.send(state).unwrap();
        }
        ControlFlow::Continue(())
    }
}

#[tokio::test(start_paused = true)]
async fn usb_trust_recovery_is_scoped_to_the_first_setup_and_the_same_phone() {
    let stale = Failure::Usb(UsbProbeError::TrustRequired);
    for (first_setup, renewal, replacement) in [
        (true, Ok(()), PHONE),
        (true, Ok(()), OTHER),
        (true, Err(PairingError::Denied), PHONE),
        (false, Ok(()), PHONE),
    ] {
        let phone = FakePhone::new(Some(PHONE), [Session::Failure(stale), Session::Connected]);
        phone.renew_result.set(renewal);
        let (_send, mut commands) = mpsc::channel(4);
        let mut inputs = rig(&mut commands, (), None);
        let mut state = DeviceState {
            first_setup,
            ..DeviceState::default()
        };
        let connected = Cell::new(false);
        let emit = |event| {
            if let DeviceEvent::Status(status, detail) = event {
                if detail
                    == message!(
                        "正在重新请求 USB 信任。请在这台 iPhone 上点「信任」并输入锁屏密码。"
                    )
                {
                    phone.attached.set(Some(replacement));
                }
                if status == (ConnState::Connected { wireless: false }) {
                    connected.set(true);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        };
        let mut id = USB_ID;
        let result = attempt_usb(
            &phone,
            &mut inputs,
            &emit,
            &mut state,
            &record(PHONE),
            &mut id,
        )
        .await;
        let should_connect = first_setup && renewal.is_ok() && replacement == PHONE;
        assert_eq!(connected.get(), should_connect);
        assert_eq!(phone.attempts().len(), if should_connect { 2 } else { 1 });
        let calls = phone.calls.borrow();
        assert_eq!(
            calls
                .iter()
                .filter(|(_, call)| matches!(call, Call::RenewTrust(serial) if serial == PHONE))
                .count(),
            if first_setup { 1 } else { 0 },
        );
        assert!(
            !calls
                .iter()
                .any(|(_, call)| matches!(call, Call::Forget | Call::Pair))
        );
        if !first_setup {
            assert_eq!(result.ok(), Some(stale));
        } else if renewal.is_err() {
            assert_eq!(result.ok(), Some(Failure::Trust(PairingError::Denied)));
        } else if replacement != PHONE {
            assert_eq!(result.ok(), Some(Failure::Usb(UsbProbeError::NoUsbDevice)));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn pairing_retries_on_request_and_success_connects_over_wifi_first() {
    let phone = FakePhone::new(Some(PHONE), [Session::Connected]);
    phone.record.set(Err(WifiProbeError::NoPairingRecord));
    phone
        .pairings
        .borrow_mut()
        .extend([Pairing::Failure(PairingError::Denied), Pairing::Success]);
    let (send, mut commands) = mpsc::channel(8);
    let (events, mut statuses) = mpsc::unbounded_channel();
    let mut inputs = rig(&mut commands, (), None);
    let emit = |event| {
        let feedback = match event {
            DeviceEvent::Status(state, message) => Some((state, message)),
            DeviceEvent::PairingPrompt(message) => Some((ConnState::Pairing, message)),
            DeviceEvent::DeviceInfo(info) => {
                assert_eq!(info.model, "iPhone");
                None
            }
            _ => None,
        };
        if let Some(feedback) = feedback {
            events.send(feedback).unwrap();
        }
        ControlFlow::Continue(())
    };
    let verify = async {
        assert_eq!(feedback(&mut statuses).await.0, ConnState::Setup);
        for outcome in [ConnState::Setup, ConnState::Connecting] {
            send.send(DeviceCommand::RequestPair).await.unwrap();
            let search = message!("正在查找通过 USB 连接的 iPhone…");
            assert_eq!(
                feedback(&mut statuses).await,
                (ConnState::Pairing, search.clone())
            );
            assert_eq!(feedback(&mut statuses).await, (ConnState::Pairing, search));
            assert_eq!(
                feedback(&mut statuses).await,
                (
                    ConnState::Pairing,
                    message!(
                        "正在等待 iPhone 信任此电脑。请解锁手机，按提示点「信任」并输入锁屏密码。"
                    )
                )
            );
            let (state, prompt) = feedback(&mut statuses).await;
            assert_eq!(state, outcome);
            if state == ConnState::Setup {
                assert_eq!(prompt, PairingError::Denied.message());
                assert!(
                    timeout(Duration::from_secs(12), statuses.recv())
                        .await
                        .is_err()
                );
            }
        }
        assert_eq!(
            feedback(&mut statuses).await.0,
            ConnState::Connected { wireless: true }
        );
        send.send(DeviceCommand::Shutdown).await.unwrap();
    };
    tokio::join!(run(&phone, &mut inputs, &emit), verify);
    assert_eq!(phone.attempts(), [Transport::Wifi]);
}

async fn feedback(
    events: &mut mpsc::UnboundedReceiver<(ConnState, Message)>,
) -> (ConnState, Message) {
    timeout(Duration::from_secs(1), events.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn usb_detach_retries_wifi_and_healthy_wifi_ignores_cable_changes() {
    let phone = FakePhone::new(
        Some(PHONE),
        [
            Session::Failure(OFFLINE),
            Session::Connected,
            Session::Connected,
        ],
    );
    let (send, mut commands) = mpsc::channel(8);
    let (wake, signals) = mpsc::channel(8);
    let (detach, detached) = mpsc::channel(8);
    let (events, mut statuses) = mpsc::unbounded_channel();
    let mut inputs = rig(&mut commands, signals, Some(detached));
    let emit = collect_status(events);
    let verify = async {
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connected { wireless: false }).await;
        detach.send(USB_ID + 1).await.unwrap();
        assert!(
            timeout(Duration::from_secs(1), statuses.recv())
                .await
                .is_err()
        );

        phone.attached.set(None);
        let disconnected = Instant::now();
        detach.send(USB_ID).await.unwrap();
        status(&mut statuses, ConnState::Waiting).await;
        status(&mut statuses, ConnState::Connecting).await;
        assert_eq!(disconnected.elapsed(), Duration::from_secs(4));
        status(&mut statuses, ConnState::Connected { wireless: true }).await;

        phone.attached.set(Some(PHONE));
        assert!(
            timeout(Duration::from_secs(1), statuses.recv())
                .await
                .is_err()
        );
        phone.attached.set(None);
        detach.send(USB_ID).await.unwrap();
        assert!(
            timeout(Duration::from_secs(1), statuses.recv())
                .await
                .is_err()
        );
        drop(wake);
        drop(send);
    };
    tokio::join!(run(&phone, &mut inputs, &emit), verify);
    assert_eq!(
        phone.attempts(),
        [Transport::Wifi, Transport::Usb(USB_ID), Transport::Wifi]
    );
}

#[tokio::test(start_paused = true)]
async fn multi_device_usb_interruption_does_not_stall_or_restart_wifi_peer() {
    // Pin each backend to one record. Two unmodified NativeDevices sharing a
    // directory would both run the same single-phone selection policy.
    let a = FakePhone::new(
        Some(PHONE),
        [
            Session::Failure(OFFLINE),
            Session::SlowSet,
            Session::Connected,
        ],
    );
    let b = FakePhone::new(None, [Session::SlowPull]);
    b.record.set(Ok(OTHER));
    let (send_a, mut commands_a) = mpsc::channel(4);
    let (send_b, mut commands_b) = mpsc::channel(4);
    let (detach, detached) = mpsc::channel(1);
    let mut inputs_a = rig(&mut commands_a, (), Some(detached));
    let mut inputs_b = rig(&mut commands_b, (), None);
    let (events, mut results) = mpsc::unbounded_channel();
    let collect = |phone| {
        let events = events.clone();
        move |event| {
            if let DeviceEvent::PushResult(id, result) = event {
                events.send((phone, id, result)).unwrap();
            }
            ControlFlow::Continue(())
        }
    };
    let (states, mut statuses) = mpsc::unbounded_channel();
    let status_a = collect_status(states);
    let result_a = collect(PHONE);
    let emit_a = |event| match event {
        DeviceEvent::Status(..) => status_a(event),
        _ => result_a(event),
    };
    let emit_b = collect(OTHER);
    let verify = async {
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connected { wireless: false }).await;
        b.request_started.notified().await;
        b.release_request.notify_one();

        // Deliberately reuse an ID across workers. Only A's write is blocked.
        let push = |text: &str, id| DeviceCommand::Push(Clip::Text(text.into()), Some(id));
        send_a.try_send(push("A", 1)).unwrap();
        a.request_started.notified().await;
        send_b.try_send(push("B", 1)).unwrap();
        assert_eq!(results.recv().await, Some((OTHER, Some(1), Ok(()))));

        a.attached.set(None);
        detach.try_send(USB_ID).unwrap();
        status(&mut statuses, ConnState::Waiting).await;
        assert_eq!(
            results.recv().await,
            Some((PHONE, Some(1), Err(PasteboardError::Disconnected)))
        );
        send_b.try_send(push("B again", 2)).unwrap();
        assert_eq!(results.recv().await, Some((OTHER, Some(2), Ok(()))));
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connected { wireless: true }).await;
        drop((send_a, send_b));
    };
    timeout(Duration::from_secs(15), async {
        tokio::join!(
            run(&a, &mut inputs_a, &emit_a),
            run(&b, &mut inputs_b, &emit_b),
            verify
        )
    })
    .await
    .unwrap();
    assert_eq!(
        a.attempts(),
        [Transport::Wifi, Transport::Usb(USB_ID), Transport::Wifi]
    );
    assert_eq!(b.attempts(), [Transport::Wifi]);
    assert!(a.pushed.into_inner() == [Clip::Text("A".into())]);
    assert!(b.pushed.into_inner() == [Clip::Text("B".into()), Clip::Text("B again".into())]);
}

#[tokio::test(start_paused = true)]
async fn pushes_queued_during_a_slow_pull_are_delivered_fifo() {
    let phone = FakePhone::new(None, [Session::SlowPull]);
    let (send, mut commands) = mpsc::channel(4);
    let (events, mut statuses) = mpsc::unbounded_channel();
    let (result, mut results) = mpsc::unbounded_channel();
    let mut inputs = Inputs {
        commands: &mut commands,
        signals: Some(()),
        detached: None,
    };
    let emit_status = collect_status(events);
    let emit = |event| match event {
        DeviceEvent::PushResult(id, reply) => {
            result.send((id, reply)).unwrap();
            ControlFlow::Continue(())
        }
        event => emit_status(event),
    };
    let verify = async {
        status(&mut statuses, ConnState::Connecting).await;
        status(&mut statuses, ConnState::Connected { wireless: true }).await;
        for (id, text) in [(17, "First copy"), (18, "Second copy")] {
            send.try_send(DeviceCommand::Push(Clip::Text(text.into()), Some(id)))
                .unwrap();
        }
        sleep(Duration::from_secs(1)).await;
        assert!(phone.pushed.borrow().is_empty());
        phone.release_request.notify_one();
        for id in [17, 18] {
            assert_eq!(
                timeout(Duration::from_secs(1), results.recv())
                    .await
                    .unwrap(),
                Some((Some(id), Ok(()))),
            );
        }
        send.send(DeviceCommand::Shutdown).await.unwrap();
    };
    tokio::join!(run(&phone, &mut inputs, &emit), verify);
    assert!(
        phone.pushed.into_inner()
            == [
                Clip::Text("First copy".into()),
                Clip::Text("Second copy".into()),
            ]
    );
}

#[tokio::test(start_paused = true)]
async fn resume_or_forget_interrupts_a_slow_set_and_fails_outstanding_pushes() {
    for forget in [false, true] {
        let phone = FakePhone::new(None, [Session::SlowSet, Session::Connected]);
        let (send, mut commands) = mpsc::channel(4);
        let (wake, signals) = mpsc::channel(1);
        let (events, mut statuses) = mpsc::unbounded_channel();
        let (result, mut results) = mpsc::unbounded_channel();
        let mut inputs = rig(&mut commands, signals, None);
        let emit_status = collect_status(events);
        let emit = |event| match event {
            DeviceEvent::PushResult(id, reply) => {
                result.send((id, reply)).unwrap();
                ControlFlow::Continue(())
            }
            event => emit_status(event),
        };
        let verify = async {
            status(&mut statuses, ConnState::Connecting).await;
            status(&mut statuses, ConnState::Connected { wireless: true }).await;
            send.send(DeviceCommand::Push(Clip::Text("In flight".into()), Some(1)))
                .await
                .unwrap();
            timeout(Duration::from_secs(1), phone.request_started.notified())
                .await
                .unwrap();
            for (id, text) in [(2, "First waiting copy"), (3, "Second waiting copy")] {
                send.try_send(DeviceCommand::Push(Clip::Text(text.into()), Some(id)))
                    .unwrap();
            }
            // Give the worker a chance to queue the copies before interrupting.
            sleep(Duration::from_secs(1)).await;
            assert!(results.try_recv().is_err());
            let interrupted = Instant::now();
            if forget {
                send.send(DeviceCommand::Forget).await.unwrap();
                status(&mut statuses, ConnState::Setup).await;
            } else {
                wake.send(HostSignal::Resumed).await.unwrap();
                status(&mut statuses, ConnState::Connecting).await;
                status(&mut statuses, ConnState::Connected { wireless: true }).await;
            }
            assert_eq!(Instant::now(), interrupted);
            for id in 1..=3 {
                assert_eq!(
                    results.try_recv(),
                    Ok((Some(id), Err(PasteboardError::Disconnected)))
                );
            }
            assert!(results.try_recv().is_err());
            send.send(DeviceCommand::Shutdown).await.unwrap();
        };
        tokio::join!(run(&phone, &mut inputs, &emit), verify);
        assert!(phone.pushed.into_inner() == [Clip::Text("In flight".into())]);
    }
}

#[test]
fn file_target_changes_only_on_replacement_or_forget() {
    let mut state = DeviceState::default();
    assert!(!state.select(&record(PHONE)));
    let send = copiago_core::clip::FileWrite::for_target(state.target_epoch);
    state.misses = FAST_RETRIES + 1;
    assert!(!state.select(&record(PHONE)));
    assert_eq!(state.misses, FAST_RETRIES + 1);
    assert!(send.matches_target(state.target_epoch));
    assert!(state.select(&record(OTHER)));
    assert_eq!(state.misses, 0);
    assert!(!send.matches_target(state.target_epoch));
    assert!(state.select(&record(PHONE)));
    assert!(!send.matches_target(state.target_epoch));
    let latest = copiago_core::clip::FileWrite::for_target(state.target_epoch);
    state.forget();
    assert!(!latest.matches_target(state.target_epoch));
}
