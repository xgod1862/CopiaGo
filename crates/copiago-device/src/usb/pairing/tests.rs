use idevice::Idevice;
use plist::{Dictionary, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::*;

#[tokio::test]
async fn wifi_connections_are_enabled_when_false_or_unset() {
    for reported in [Some(true), Some(false), None] {
        let (host, mut phone) = duplex(4096);
        let mut lockdown = LockdownClient::new(Idevice::new(Box::new(host), "test"));
        let fixture = async move {
            let request = receive(&mut phone).await;
            assert_request(&request, "Request", "GetValue");
            assert_request(&request, "Key", "EnableWifiConnections");
            assert_request(&request, "Domain", "com.apple.mobile.wireless_lockdown");
            let response = match reported {
                Some(value) => Dictionary::from_iter([("Value", value)]),
                None => Dictionary::from_iter([("Error", "MissingValue")]),
            };
            reply(&mut phone, response).await;
            if reported != Some(true) {
                let request = receive(&mut phone).await;
                assert_request(&request, "Request", "SetValue");
                assert_request(&request, "Key", "EnableWifiConnections");
                assert_request(&request, "Domain", "com.apple.mobile.wireless_lockdown");
                assert_eq!(request.get("Value"), Some(&true.into()));
                reply(&mut phone, Dictionary::new()).await;
            }
        };
        let (result, ()) = tokio::join!(enable_wifi_connections(&mut lockdown), fixture);
        assert!(result.is_ok());
    }
}

fn assert_request(request: &Dictionary, key: &str, expected: &str) {
    assert_eq!(request.get(key).and_then(Value::as_string), Some(expected));
}

async fn receive(phone: &mut DuplexStream) -> Dictionary {
    let length = phone.read_u32().await.unwrap();
    assert!((1..16_384).contains(&length));
    let mut buffer = vec![0; length as usize];
    phone.read_exact(&mut buffer).await.unwrap();
    plist::from_bytes(&buffer).unwrap()
}

async fn reply(phone: &mut DuplexStream, fields: Dictionary) {
    let mut buffer = Vec::new();
    Value::Dictionary(fields)
        .to_writer_xml(&mut buffer)
        .unwrap();
    phone.write_u32(buffer.len() as u32).await.unwrap();
    phone.write_all(&buffer).await.unwrap();
}
