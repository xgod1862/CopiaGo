use std::{collections::VecDeque, env, fs};

use copiago_core::paths;
use idevice::{ReadWrite, RsdService, mobile_image_mounter::ImageMounter};
use plist::{Dictionary, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::*;

mod cryptex;
mod personalized;

fn fields<const N: usize>(items: [(&str, Value); N]) -> Dictionary {
    items
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn service(port: u16) -> idevice::rsd::RsdService {
    idevice::rsd::RsdService {
        entitlement: String::new(),
        port,
        uses_remote_xpc: false,
        features: None,
        service_version: None,
    }
}

fn handshake(version: &str) -> RsdHandshake {
    RsdHandshake {
        protocol_version: 7,
        uuid: String::new(),
        properties: [("OSVersion".to_owned(), Value::from(version))].into(),
        services: [(ImageMounter::rsd_service_name().into_owned(), service(123))].into(),
    }
}

#[derive(Debug)]
struct ScriptedRsd {
    streams: VecDeque<(u16, DuplexStream)>,
}

impl RsdProvider for ScriptedRsd {
    async fn connect_to_service_port(
        &mut self,
        port: u16,
    ) -> Result<Box<dyn ReadWrite>, IdeviceError> {
        let (expected, stream) = self.streams.pop_front().expect("unexpected service open");
        assert_eq!(port, expected);
        Ok(Box::new(stream))
    }
}

async fn read_plist(device: &mut DuplexStream) -> Dictionary {
    let length = device.read_u32().await.unwrap();
    let mut bytes = vec![0; length as usize];
    device.read_exact(&mut bytes).await.unwrap();
    Value::from_reader_xml(bytes.as_slice())
        .unwrap()
        .into_dictionary()
        .unwrap()
}

async fn send_plist(device: &mut DuplexStream, message: Dictionary) {
    let mut body = Vec::new();
    Value::Dictionary(message).to_writer_xml(&mut body).unwrap();
    device.write_u32(body.len() as u32).await.unwrap();
    device.write_all(&body).await.unwrap();
}

fn mounter(steps: Vec<(&'static str, Dictionary)>) -> (ScriptedRsd, task::JoinHandle<()>) {
    let (client, mut device) = duplex(4096);
    let script = task::spawn(async move {
        let request = read_plist(&mut device).await;
        assert_eq!(request["Request"].as_string(), Some("RSDCheckin"));
        send_plist(&mut device, fields([("Request", "RSDCheckin".into())])).await;
        send_plist(&mut device, fields([("Request", "StartService".into())])).await;
        for (command, response) in steps {
            let request = read_plist(&mut device).await;
            assert_eq!(request["Command"].as_string(), Some(command));
            send_plist(&mut device, response).await;
            if command == "ReceiveBytes" {
                let mut bytes =
                    vec![0; request["ImageSize"].as_unsigned_integer().unwrap() as usize];
                device.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes, personalized::IMAGE);
                send_plist(&mut device, fields([("Status", "Complete".into())])).await;
            }
        }
    });
    (
        ScriptedRsd {
            streams: [(123, client)].into(),
        },
        script,
    )
}

fn mounter_steps(enabled: bool) -> Vec<(&'static str, Dictionary)> {
    let mut steps = vec![
        ("LookupImage", fields([("ImagePresent", false.into())])),
        (
            "CopyDevices",
            fields([("EntryList", Value::Array(Vec::new()))]),
        ),
    ];
    if enabled {
        steps.push((
            "QueryDeveloperModeStatus",
            fields([("DeveloperModeStatus", true.into())]),
        ));
    }
    steps
}

#[tokio::test]
#[ignore = "contacts Apple over authenticated TLS without any personalization fields"]
async fn apple_tss_returns_a_business_response_without_device_identifiers() {
    let result = within(
        SIGN_TIMEOUT,
        signing::request_ticket(Dictionary::new(), ImageKind::Cryptex),
    )
    .await;
    assert_eq!(result, Err(StepError::Kind("TSSError")));
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let temp = env::temp_dir().canonicalize().unwrap();
        let base = env::var_os("ICB_DATA_DIR")
            .and_then(|path| fs::canonicalize(path).ok())
            .filter(|path| path.starts_with(&temp))
            .unwrap_or(temp);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("copiago-setup-test-{}-{id}", std::process::id()));
        paths::ensure_data_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
