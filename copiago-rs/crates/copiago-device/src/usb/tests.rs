use super::*;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU32, Ordering};

use idevice::usbmuxd::{
    RawPacket,
    server::{UsbmuxdServerRequest, UsbmuxdServerResponse},
};
use plist::{Dictionary, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    runtime::Builder,
    task::JoinHandle,
};

const UDID: &str = "00008030-001234567890ABCD";

fn run(test: impl Future<Output = ()>) {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(Duration::from_secs(10), test).await.unwrap();
        });
}

async fn mock_device_lists(lists: Vec<Vec<Value>>) -> (UsbmuxdAddr, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = UsbmuxdAddr::TcpSocket(listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        for list in lists {
            let (mut socket, _) = listener.accept().await.unwrap();
            let size = socket.read_u32_le().await.unwrap();
            assert!((16..4096).contains(&size));
            let mut packet = vec![0; size as usize];
            packet[..4].copy_from_slice(&size.to_le_bytes());
            socket.read_exact(&mut packet[4..]).await.unwrap();
            let request = RawPacket::try_from(packet.as_slice()).unwrap();
            assert!(matches!(
                UsbmuxdServerRequest::decode(&request).unwrap(),
                UsbmuxdServerRequest::ListDevices
            ));
            let response = UsbmuxdServerResponse::DeviceList(list);
            socket
                .write_all(&Vec::from(response.into_packet(request.tag)))
                .await
                .unwrap();
        }
    });
    (addr, task)
}

fn mux_device(device_id: u32, transport: &str) -> Value {
    mux_device_for(device_id, transport, UDID)
}

fn mux_device_for(device_id: u32, transport: &str, serial: &str) -> Value {
    let properties = Dictionary::from_iter([
        ("ConnectionType", transport.into()),
        ("SerialNumber", serial.into()),
        ("NetworkAddress", Value::Data(vec![2; 16])),
    ]);
    Value::Dictionary(Dictionary::from_iter([
        ("DeviceID", device_id.into()),
        ("Properties", Value::Dictionary(properties)),
    ]))
}

#[test]
fn initial_pairing_allows_time_for_the_new_service_to_enumerate() {
    run(async {
        let (addr, task) = mock_device_lists(vec![
            vec![],
            vec![mux_device(2, "USB"), mux_device(3, "USB")],
        ])
        .await;
        let local = LocalFixture::new();
        let result = pair_over_usb(&addr, &Notify::new(), &local.root, true, Some(17), |_| {
            ControlFlow::Continue(())
        })
        .await;
        assert_eq!(
            result,
            Err(PairingError::Usb(UsbProbeError::MultipleUsbDevices(2)))
        );
        task.await.unwrap();
    });
}

#[test]
fn an_arrival_rechecks_the_full_list_before_trust() {
    run(async {
        let (addr, task) = mock_device_lists(vec![
            vec![mux_device(1, "Network")],
            vec![mux_device(2, "USB")],
        ])
        .await;
        let arrival = Notify::new();
        let prompt = |_| {
            arrival.notify_one();
            ControlFlow::Continue(())
        };
        let ready = pairing::pairing_provider(&addr, &arrival, None, &prompt);
        let provider = timeout(Duration::from_millis(800), ready)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(provider.udid, UDID);
        task.await.unwrap();
    });
}

#[test]
fn multi_device_arrival_excludes_an_already_enrolled_usb_phone() {
    run(async {
        let local = LocalFixture::new();
        let record = local
            .root
            .join(DEVICE_DATA_DIR)
            .join(format!("remote_{UDID}.plist"));
        fs::write(&record, b"fixture").unwrap();
        crate::profiles::enroll(&record, 17).unwrap();
        let new_serial = "00008030-001234567890ABCE";
        let (addr, task) = mock_device_lists(vec![
            vec![mux_device(1, "USB")],
            vec![mux_device(1, "USB"), mux_device_for(2, "USB", new_serial)],
        ])
        .await;
        let arrival = Notify::new();
        let prompt = |_| {
            arrival.notify_one();
            ControlFlow::Continue(())
        };
        let ready = pairing::pairing_provider(&addr, &arrival, Some(&local.root), &prompt);
        let provider = timeout(Duration::from_millis(800), ready)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(provider.udid, new_serial);
        task.await.unwrap();
        fs::remove_file(record.with_extension("slot")).unwrap();
        fs::remove_file(record).unwrap();
    });
}

#[test]
fn pairing_stops_before_trust_or_writes_when_usb_selection_is_ambiguous() {
    run(async {
        let local = LocalFixture::new();
        for devices in [
            vec![mux_device(4, "Network")],
            vec![mux_device(4, "USB"), mux_device(5, "USB")],
        ] {
            let multiple = devices.len() > 1;
            let (addr, task) = mock_device_lists(vec![devices]).await;
            let result = pair_over_usb(&addr, &Notify::new(), &local.root, true, Some(17), |_| {
                ControlFlow::Break(())
            })
            .await;
            let expected = if multiple {
                PairingError::Usb(UsbProbeError::MultipleUsbDevices(2))
            } else {
                PairingError::Stopped
            };
            assert_eq!(result, Err(expected));
            assert!(
                fs::read_dir(local.root.join(DEVICE_DATA_DIR))
                    .unwrap()
                    .next()
                    .is_none()
            );
            task.await.unwrap();
        }
    });
}

#[tokio::test]
#[ignore = "requires a dedicated trusted USB iPhone with an empty pasteboard"]
async fn usb_push_round_trip() {
    let root =
        std::env::var_os("ICB_DATA_DIR").expect("set ICB_DATA_DIR to an isolated test directory");
    let addr = UsbmuxdAddr::default();
    let (mut tunnel, _) = timeout(
        PROBE_TIMEOUT,
        open_single_usb_tunnel(&addr, Path::new(&root)),
    )
    .with_subscriber(Dispatch::none())
    .await
    .expect("USB tunnel timed out")
    .expect("USB tunnel unavailable");
    let checked = crate::pasteboard::verify_push_round_trip(
        &mut tunnel.adapter,
        &tunnel.rsd,
        Path::new(&root),
    )
    .await;
    let _ = tunnel.adapter.close().await;
    checked.expect("USB clipboard round trip");
}

struct LocalFixture {
    root: PathBuf,
}

impl LocalFixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "copiago-device-test-{}-{number}",
                std::process::id()
            ));
            match fs::create_dir(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        };
        let devices = root.join(DEVICE_DATA_DIR);
        fs::create_dir(&devices).unwrap();
        Self { root }
    }
}

impl Drop for LocalFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir(self.root.join(DEVICE_DATA_DIR));
        let _ = fs::remove_dir(&self.root);
    }
}
