use std::net::{SocketAddrV4, SocketAddrV6};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use idevice::remote_pairing::compute_auth_tag;

use super::*;

const TEST_IRK: [u8; 16] = [33; 16];

fn advertisement(ipv4: bool, tagged: bool) -> Advertisement {
    let identifier = "test-service-id";
    Advertisement {
        ipv4: ipv4.then(|| "192.0.2.7:49152".parse::<SocketAddrV4>().unwrap()),
        ipv6: Some("[fe80::123%7]:49152".parse::<SocketAddrV6>().unwrap()),
        identifier: Some(identifier.to_string()),
        auth_tag: tagged.then(|| STANDARD.encode(compute_auth_tag(&TEST_IRK, identifier))),
    }
}

#[test]
fn automatic_connection_uses_only_addresses_with_a_verified_pairing_tag() {
    let matching = advertisement(true, true)
        .into_candidate(Some(&TEST_IRK))
        .unwrap();
    assert!(matching.auth_tag_matches());
    assert_eq!(
        matching
            .addresses()
            .map(|ip| ip.is_ipv4())
            .collect::<Vec<_>>(),
        [true, false]
    );

    assert!(
        advertisement(true, true)
            .into_candidate(Some(&[34; 16]))
            .is_none()
    );
    let mut invalid = advertisement(true, true);
    invalid.identifier = Some("different-id".to_string());
    assert!(invalid.into_candidate(Some(&TEST_IRK)).is_none());

    let mut invalid = advertisement(true, true);
    invalid.auth_tag = Some(String::new());
    assert!(invalid.into_candidate(Some(&TEST_IRK)).is_none());

    let mut invalid = advertisement(true, true);
    invalid.identifier = None;
    assert!(invalid.into_candidate(Some(&TEST_IRK)).is_none());

    let tagless = advertisement(true, false)
        .into_candidate(Some(&TEST_IRK))
        .unwrap();
    let old_record = advertisement(true, true).into_candidate(None).unwrap();
    assert!(matched_addresses(&[tagless, old_record]).is_empty());
    assert_eq!(
        matched_addresses(&[tagless, matching, old_record]),
        matching.addresses().collect::<Vec<_>>()
    );
}
