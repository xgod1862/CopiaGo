mod notifications;
mod outbound;
mod upload;

use std::{ops::ControlFlow, path::Path};

use copiago_core::{
    clip::{FileDelivery, FileOffer, PasteboardChange},
    files::ReceivedFile,
    i18n::Language,
    settings::Settings,
};
use idevice::{
    RemoteXpcClient, RsdService,
    notification_proxy::NotificationProxyClient,
    rsd::RsdHandshake,
    tcp::handle::AdapterHandle,
    xpc::{Dictionary, XPCObject},
};
use plist::Value;
use tokio::time::timeout;
use tracing::{Dispatch, instrument::WithSubscriber};

use crate::{DeviceCommand, DeviceEvent, FileProgress};

use super::{
    FileTransferError, METADATA_TIMEOUT, NOTIFICATIONS, PasteboardBackend, PasteboardError,
    PasteboardState, PullPolicy, PullReply, SetItem,
    content::{INLINE_TEXT, PNG_UTI, Snapshot, change_id},
    file_receive,
    file_transfer::{self, Method},
    pull_snapshot, watch,
};

#[cfg(test)]
pub(crate) use tests::verify_push_round_trip;

pub(crate) const PASTEBOARD_SERVICE: &str = "com.apple.coredevice.pasteboardservice";
pub(super) const GENERAL_PASTEBOARD: &str = "general";

pub(crate) async fn read_rsd_types(
    adapter: &mut AdapterHandle,
    rsd: &RsdHandshake,
    data_dir: &Path,
) -> Result<Vec<Vec<String>>, PasteboardError> {
    let port = pasteboard_port(rsd)?;
    let mut backend = RsdPasteboard {
        adapter: adapter.clone(),
        app_port: rsd
            .services
            .get("com.apple.coredevice.appservice")
            .map(|s| s.port),
        port,
        data_dir,
    };
    let snapshot = pull_snapshot(&mut backend, PullPolicy::AllPromised).await?;
    Ok(snapshot.into_item_types())
}

pub(crate) struct WatchOptions<'a> {
    pub data_dir: &'a Path,
    pub wireless: bool,
    pub language: Language,
    pub follow_saved_language: bool,
}

impl WatchOptions<'_> {
    pub(super) fn filename_language(&self) -> Language {
        if self.follow_saved_language {
            Settings::load(self.data_dir).language.resolve()
        } else {
            self.language
        }
    }
}

pub(crate) async fn watch_rsd(
    adapter: &mut AdapterHandle,
    rsd: &mut RsdHandshake,
    options: WatchOptions<'_>,
    state: &mut PasteboardState,
    next_command: impl AsyncFnMut(bool) -> Option<DeviceCommand>,
    emit: impl FnMut(DeviceEvent) -> ControlFlow<()>,
) -> Result<Option<DeviceCommand>, PasteboardError> {
    let port = pasteboard_port(rsd)?;
    let mut notifications = None;
    let mut log = notifications::Notifications::default();

    let mut backend = RsdPasteboard {
        adapter: adapter.clone(),
        app_port: rsd
            .services
            .get("com.apple.coredevice.appservice")
            .map(|s| s.port),
        port,
        data_dir: options.data_dir,
    };
    watch(
        &mut backend,
        async || {
            // Only this lane owns the subscription. The metadata poll runs
            // even when the phone cannot open a notification proxy at all.
            let mut proxy = match notifications.take() {
                Some(proxy) => proxy,
                None => {
                    let proxy = timeout(METADATA_TIMEOUT, subscribe(adapter, rsd, &mut log))
                        .with_subscriber(Dispatch::none())
                        .await
                        .map_err(|_| {
                            log.failure("subscribe", None);
                            PasteboardError::NotificationsUnavailable
                        })??;
                    log.subscribed();
                    proxy
                }
            };
            // Don't announce a recovery on each handshake in a disconnect loop.
            // Keep the same framed read alive when the stability timer expires.
            let name = {
                let mut read = std::pin::pin!(
                    proxy
                        .receive_notification()
                        .with_subscriber(Dispatch::none())
                );
                let received = if log.recovering() {
                    match timeout(std::time::Duration::from_secs(30), &mut read).await {
                        Ok(result) => result,
                        Err(_) => {
                            log.recovered();
                            read.await
                        }
                    }
                } else {
                    read.await
                };
                received.map_err(|error| {
                    log.failure("receive", Some(&error));
                    PasteboardError::NotificationsClosed
                })?
            };
            log.recovered();
            notifications = Some(proxy);
            Ok(name)
        },
        options.wireless,
        || options.filename_language(),
        state,
        next_command,
        emit,
    )
    .await
}

fn pasteboard_port(rsd: &RsdHandshake) -> Result<u16, PasteboardError> {
    rsd.services
        .get(PASTEBOARD_SERVICE)
        .map(|service| service.port)
        .ok_or(PasteboardError::ServiceMissing)
}

async fn subscribe(
    adapter: &mut AdapterHandle,
    rsd: &mut RsdHandshake,
    log: &mut notifications::Notifications,
) -> Result<NotificationProxyClient, PasteboardError> {
    let mut notifications = NotificationProxyClient::connect_rsd(adapter, rsd)
        .await
        .map_err(|error| {
            log.failure("connect", Some(&error));
            PasteboardError::NotificationsUnavailable
        })?;
    notifications
        .observe_notification(NOTIFICATIONS[0])
        .await
        .map_err(|error| {
            log.failure("observe", Some(&error));
            PasteboardError::NotificationsUnavailable
        })?;
    for name in &NOTIFICATIONS[1..] {
        let _ = notifications.observe_notification(*name).await;
    }
    Ok(notifications)
}

/// One lane of pasteboard I/O. Each request opens its own service connection, and
/// the tunnel adapter multiplexes connections, so forks can run requests at once.
struct RsdPasteboard<'a> {
    adapter: AdapterHandle,
    port: u16,
    app_port: Option<u16>,
    data_dir: &'a Path,
}

impl RsdPasteboard<'_> {
    async fn request(&mut self, request: XPCObject) -> Result<Value, PasteboardError> {
        self.guarded_request(request, None).await
    }

    async fn guarded_request(
        &mut self,
        request: XPCObject,
        image: Option<&super::ImageFence>,
    ) -> Result<Value, PasteboardError> {
        // A request owns its service connection. Cancellation drops it, so a
        // late reply cannot be consumed as the next request's reply.
        async {
            let failed = |_| PasteboardError::RequestFailed;
            let stream = self
                .adapter
                .connect(self.port)
                .await
                .map_err(|_| PasteboardError::RequestFailed)?;
            let mut client = RemoteXpcClient::new(stream).await.map_err(failed)?;
            client.do_handshake().await.map_err(failed)?;
            if let Some(fence) = image {
                fence.check(self).await?;
            }
            client.send_object(request, true).await.map_err(failed)?;
            client.recv().await.map_err(failed)
        }
        // Upstream tracing can render the full XPC payload.
        .with_subscriber(Dispatch::none())
        .await
    }
}

impl PasteboardBackend for RsdPasteboard<'_> {
    async fn upload(
        &mut self,
        file: crate::Upload,
        id: u64,
        progress: &mut dyn FnMut(crate::UploadProgress),
    ) -> Result<(), crate::UploadError> {
        self.stream_upload(file, id, progress).await
    }
    fn fork(&self) -> Self {
        Self {
            adapter: self.adapter.clone(),
            port: self.port,
            app_port: self.app_port,
            data_dir: self.data_dir,
        }
    }

    async fn pull(&mut self, policy: PullPolicy) -> Result<PullReply, PasteboardError> {
        // Bound every reply body before decoding so oversized pasteboard items
        // cannot allocate unbounded memory.
        match file_transfer::pull_policy(&mut self.adapter, self.port, policy).await {
            Ok(snapshot) => Ok(PullReply::Snapshot(snapshot)),
            Err(FileTransferError::TooLarge) => Ok(PullReply::TooLarge),
            Err(FileTransferError::TimedOut) => Err(PasteboardError::RequestTimeout),
            Err(_) => Err(PasteboardError::RequestFailed),
        }
    }

    async fn alternate_listing(&mut self) -> Result<Snapshot, PasteboardError> {
        file_transfer::listing(&mut self.adapter, self.port)
            .await
            .map_err(|_| PasteboardError::RequestFailed)
    }

    async fn resolve_alternate(
        &mut self,
        item_index: usize,
        uti: &str,
    ) -> Result<Vec<u8>, PasteboardError> {
        file_transfer::resolve_alternate_image(&mut self.adapter, self.port, item_index, uti)
            .await
            .map_err(|_| PasteboardError::RequestFailed)
    }

    async fn set(
        &mut self,
        item: SetItem,
        accepted: &mut Option<PasteboardChange>,
        image: Option<&super::ImageFence>,
    ) -> Result<(), PasteboardError> {
        if let SetItem::File {
            delivery,
            digest,
            id,
            ..
        } = item
        {
            return self.send_file(item, delivery, digest, id, accepted).await;
        }
        let reply = self.guarded_request(set_request(item), image).await?;
        *accepted = set_reply(&reply)?;
        Ok(())
    }

    async fn fetch_file(
        &mut self,
        offer: FileOffer,
        folder: Option<&Path>,
        progress: &mut dyn FnMut(FileProgress),
    ) -> Result<ReceivedFile, FileTransferError> {
        file_receive::receive(self.data_dir, folder, offer, async |offer, writer| {
            file_transfer::receive_file(
                &mut self.adapter,
                self.port,
                offer,
                Method::Threshold,
                writer,
                progress,
            )
            .await
        })
        .await
    }
}

pub(super) fn pull_request(policy: PullPolicy) -> XPCObject {
    let (name, options) = match policy {
        PullPolicy::AllPromised => ("allPromised", Dictionary::new()),
        PullPolicy::PromiseSecondary => ("promiseSecondary", Dictionary::new()),
        PullPolicy::AllResolved => ("allResolved", Dictionary::new()),
        PullPolicy::Threshold(bytes) => (
            "thresholdData",
            Dictionary::from_iter([("bytes".to_owned(), XPCObject::Int64(bytes))]),
        ),
    };
    let policy = Dictionary::from_iter([(name.to_owned(), XPCObject::Dictionary(options))]);
    idevice::xpc!({
        "command": "PULL",
        "pasteboardName": GENERAL_PASTEBOARD,
        "dataPolicy": XPCObject::Dictionary(policy),
    })
}

fn set_request(item: SetItem) -> XPCObject {
    let entry = |uti: &str, bytes: Vec<u8>| {
        (
            uti.to_owned(),
            idevice::xpc!({ "data": XPCObject::Data(bytes) }),
        )
    };
    let file_types;
    let (types, data): (&[&str], Dictionary) = match item {
        SetItem::Images(images, _) => {
            // A sequence of SETs would overwrite all but the last image.
            return set_items_request(
                images
                    .into_iter()
                    .map(|bytes| {
                        let data = Dictionary::from_iter([entry(PNG_UTI, bytes)]);
                        idevice::xpc!({
                            "types": vec![PNG_UTI],
                            "data": XPCObject::Dictionary(data),
                        })
                    })
                    .collect(),
            );
        }
        SetItem::Text(text) => (
            &INLINE_TEXT,
            INLINE_TEXT
                .into_iter()
                .map(|uti| entry(uti, text.as_bytes().to_vec()))
                .collect(),
        ),
        SetItem::File {
            bytes, delivery, ..
        } => {
            file_types = [delivery.uti()];
            (
                &file_types,
                Dictionary::from_iter([entry(file_types[0], bytes)]),
            )
        }
        SetItem::Png(bytes) => (&[PNG_UTI], Dictionary::from_iter([entry(PNG_UTI, bytes)])),
    };
    let item = idevice::xpc!({
        "types": types.to_vec(),
        "data": XPCObject::Dictionary(data),
    });
    set_items_request(vec![item])
}

fn set_items_request(items: Vec<XPCObject>) -> XPCObject {
    idevice::xpc!({
        "command": "SET",
        "pasteboardName": GENERAL_PASTEBOARD,
        "items": XPCObject::Array(items),
        "sourceMetadata": XPCObject::Null,
    })
}

fn set_reply(reply: &Value) -> Result<Option<PasteboardChange>, PasteboardError> {
    let reply = reply
        .as_dictionary()
        .ok_or(PasteboardError::RequestFailed)?;
    if reply.get("command").and_then(Value::as_string) != Some("SET_REPLY") {
        return Err(PasteboardError::RequestFailed);
    }
    Ok(reply
        .get("pasteboard")
        .and_then(Value::as_dictionary)
        .and_then(change_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pasteboard::{
        SET_TIMEOUT, pull_snapshot, read_clip,
        tests::{PUSH_TEXT, push_png},
    };
    use copiago_core::clip::Clip;
    use tokio::time::Instant;

    /// Drop only this test's proxy socket. The authenticated tunnel must
    /// still support both a second subscription and metadata reads.
    #[tokio::test]
    #[ignore = "requires ICB_DATA_DIR for a paired Wi-Fi iPhone; reads only"]
    async fn wifi_proxy_recovery_on_one_tunnel() {
        use crate::wifi::{find_paired_device, open_wifi_tunnel};
        let data_dir = std::path::PathBuf::from(std::env::var_os("ICB_DATA_DIR").unwrap());
        let phone = find_paired_device(&data_dir).expect("one paired phone");
        let (mut tunnel, _) = open_wifi_tunnel(&phone, Default::default()).await.unwrap();
        let mut backend = RsdPasteboard {
            adapter: tunnel.adapter.clone(),
            app_port: None,
            port: pasteboard_port(&tunnel.rsd).unwrap(),
            data_dir: &data_dir,
        };
        let restored = tokio::sync::Notify::new();
        let mut subscribed = 0;
        let mut connected = 0;
        let result = timeout(
            std::time::Duration::from_secs(20),
            watch(
                &mut backend,
                async || {
                    let _proxy = subscribe(
                        &mut tunnel.adapter,
                        &mut tunnel.rsd,
                        &mut notifications::Notifications::default(),
                    )
                    .await?;
                    subscribed += 1;
                    if subscribed == 1 {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        return Err(PasteboardError::NotificationsClosed);
                    }
                    // Span at least one periodic poll. The command future is
                    // re-created on every select, so delay here, not there.
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    restored.notify_one();
                    std::future::pending().await
                },
                true,
                || Language::ZhCn,
                &mut PasteboardState::default(),
                async |_| {
                    restored.notified().await;
                    None
                },
                |event| {
                    if matches!(
                        event,
                        DeviceEvent::Status(crate::ConnState::Connected { .. }, _)
                    ) {
                        connected += 1;
                    }
                    ControlFlow::Continue(())
                },
            ),
        )
        .await;
        let after = pull_snapshot(&mut backend, PullPolicy::AllPromised).await;
        tunnel.close().await.unwrap();
        assert_eq!((subscribed, connected), (2, 1));
        assert!(matches!(result, Ok(Ok(None))));
        assert!(after.is_ok());
    }

    #[test]
    fn one_set_contains_every_image_in_order() {
        let images = vec![vec![3], vec![2], vec![3]];
        let wire = set_request(SetItem::Images(images.clone(), [0; 32]))
            .encode()
            .unwrap();
        let decoded = XPCObject::decode(&wire).unwrap();
        let request = decoded.as_dictionary().unwrap();
        assert_eq!(request["command"].as_string(), Some("SET"));
        let items = request["items"].as_array().unwrap();
        assert_eq!(items.len(), images.len());
        for (item, expected) in items.iter().zip(images) {
            let data = item.as_dictionary().unwrap()["data"]
                .as_dictionary()
                .unwrap();
            assert_eq!(data.len(), 1);
            let value = &data[PNG_UTI].as_dictionary().unwrap()["data"];
            assert!(matches!(value,XPCObject::Data(bytes) if *bytes == expected));
        }
    }

    #[test]
    fn set_serializes_ordered_text_representations_and_png_bytes() {
        let png = push_png();
        for (item, types, expected) in [
            (
                SetItem::Text(PUSH_TEXT.to_owned()),
                INLINE_TEXT.as_slice(),
                PUSH_TEXT.as_bytes(),
            ),
            (
                SetItem::Png(png.clone()),
                [PNG_UTI].as_slice(),
                png.as_slice(),
            ),
        ] {
            let wire = set_request(item).encode().unwrap();
            let message = XPCObject::decode(&wire).unwrap();
            let request = message.as_dictionary().unwrap();
            assert_eq!(request.len(), 4);
            assert_eq!(request["command"].as_string(), Some("SET"));
            assert_eq!(request["pasteboardName"].as_string(), Some("general"));
            assert!(matches!(request["sourceMetadata"], XPCObject::Null));
            let items = request["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            let item = items[0].as_dictionary().unwrap();
            let ordered: Vec<_> = item["types"]
                .as_array()
                .unwrap()
                .iter()
                .map(|uti| uti.as_string().unwrap())
                .collect();
            assert_eq!(ordered, types);
            let data = item["data"].as_dictionary().unwrap();
            assert_eq!(data.len(), types.len());
            for &uti in types {
                let entry = data[uti].as_dictionary().unwrap();
                assert_eq!(entry.len(), 1);
                assert!(matches!(&entry["data"], XPCObject::Data(bytes) if bytes == expected));
            }
        }
    }

    pub(crate) async fn verify_push_round_trip(
        adapter: &mut AdapterHandle,
        rsd: &RsdHandshake,
        data_dir: &Path,
    ) -> Result<(), &'static str> {
        let port = rsd
            .services
            .get(PASTEBOARD_SERVICE)
            .ok_or("pasteboard service missing")?
            .port;
        let mut backend = RsdPasteboard {
            adapter: adapter.clone(),
            app_port: rsd
                .services
                .get("com.apple.coredevice.appservice")
                .map(|s| s.port),
            port,
            data_dir,
        };
        if !is_empty(&mut backend).await {
            return Err("preflight failed: need a verified empty pasteboard");
        }
        // Prove that restoring the empty pasteboard works before writing test data.
        restore_empty(&mut backend).await?;

        let mut state = PasteboardState::default();
        let mut check = Ok(());
        // Synthetic duplicates exercise item multiplicity separately from the
        // numbered real-photo and target-app checks in the Windows checklist.
        let duplicate_group = |count| {
            Clip::Images(vec![
                copiago_core::clip::ImageItem {
                    bytes: push_png(),
                    uti: PNG_UTI.to_owned(),
                };
                count
            ])
        };
        for (kind, clip) in [
            ("text", Clip::Text(PUSH_TEXT.to_owned())),
            (
                "png",
                Clip::Image {
                    bytes: push_png(),
                    uti: PNG_UTI.to_owned(),
                },
            ),
            ("png_2", duplicate_group(2)),
            ("png_3", duplicate_group(3)),
            ("png_10", duplicate_group(10)),
        ] {
            let started = Instant::now();
            if state.push(&mut backend, clip.clone()).await.is_err() {
                check = Err("test SET failed");
                break;
            }
            let set_elapsed = started.elapsed();
            if !read_back_matches(&mut backend, &clip).await {
                check = Err("test PULL payload mismatch");
                break;
            }
            println!(
                "{kind}_match set_ms={} round_trip_ms={}",
                set_elapsed.as_millis(),
                started.elapsed().as_millis()
            );
        }
        restore_empty(&mut backend).await?;
        println!("restored_empty");
        check
    }

    async fn is_empty(backend: &mut RsdPasteboard<'_>) -> bool {
        let request = backend.request(pull_request(PullPolicy::AllPromised));
        let Ok(Ok(reply)) = timeout(METADATA_TIMEOUT, request).await else {
            return false;
        };
        let Some(reply) = reply.as_dictionary() else {
            return false;
        };
        let Some(board) = reply.get("pasteboard").and_then(Value::as_dictionary) else {
            return false;
        };
        reply.get("command").and_then(Value::as_string) == Some("PULL_REPLY")
            && board
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            && board
                .get("sourceMetadata")
                .is_none_or(|value| value.as_string() == Some(""))
            && change_id(board).is_some()
    }

    async fn restore_empty(backend: &mut RsdPasteboard<'_>) -> Result<(), &'static str> {
        let request = backend.request(set_items_request(Vec::new()));
        let reply = timeout(SET_TIMEOUT, request)
            .await
            .map_err(|_| "restoration SET timed out")?
            .map_err(|_| "restoration SET failed")?;
        set_reply(&reply).map_err(|_| "restoration SET reply invalid")?;
        if !is_empty(backend).await {
            return Err("empty pasteboard restoration could not be verified");
        }
        Ok(())
    }

    async fn read_back_matches(backend: &mut RsdPasteboard<'_>, expected: &Clip) -> bool {
        let Ok(listing) = pull_snapshot(backend, PullPolicy::AllPromised).await else {
            return false;
        };
        let Ok(update) = read_clip(backend, listing, || Language::ZhCn).await else {
            return false;
        };
        matches!(update.event, Some(DeviceEvent::Clip { clip, .. }) if clip == *expected)
    }
}
