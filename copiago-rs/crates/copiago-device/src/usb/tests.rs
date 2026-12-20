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

async fn mock_mux(
    respond: impl FnOnce(UsbmuxdServerRequest) -> Vec<UsbmuxdServerResponse> + Send + 'static,
) -> (UsbmuxdAddr, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = UsbmuxdAddr::TcpSocket(listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let size = socket.read_u32_le().await.unwrap();
        assert!((16..4096).contains(&size));
        let mut packet = vec![0; size as usize];
        packet[..4].copy_from_slice(&size.to_le_bytes());
        socket.read_exact(&mut packet[4..]).await.unwrap();
        let request = RawPacket::try_from(packet.as_slice()).unwrap();
        for response in respond(UsbmuxdServerRequest::decode(&request).unwrap()) {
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

async fn mock_device_list(devices: Vec<Value>) -> (UsbmuxdAddr, JoinHandle<()>) {
    mock_mux(|request| {
        assert!(matches!(request, UsbmuxdServerRequest::ListDevices));
        vec![UsbmuxdServerResponse::DeviceList(devices)]
    })
    .await
}

#[test]
fn pairing_stops_before_prompt_or_writes_when_usb_selection_is_ambiguous() {
    run(async {
        let cases = [
            (vec![mux_device(4, "Network")], UsbProbeError::NoUsbDevice),
            (
                vec![mux_device(4, "USB"), mux_device(5, "USB")],
                UsbProbeError::MultipleUsbDevices(2),
            ),
        ];
        let local = LocalFixture::new();
        for (devices, expected) in cases {
            let (addr, task) = mock_device_list(devices).await;
            let result = pair_over_usb(&addr, &local.root, true, None, |_| {
                panic!("prompted for trust")
            })
            .await;
            assert_eq!(result, Err(PairingError::Usb(expected)));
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
