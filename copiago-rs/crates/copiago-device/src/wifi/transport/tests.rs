use std::net::Ipv6Addr;

use idevice::tcp::adapter::Adapter;
use tokio::io::{AsyncReadExt, duplex};

use super::*;

#[tokio::test]
async fn close_releases_both_streams_during_a_pending_adapter_connect() {
    let (data, mut data_peer) = duplex(1024);
    let (control, mut control_peer) = duplex(1024);
    let (stream, lifetime) = Transport::new(data, control);
    let mut adapter = Adapter::new(
        Box::new(stream),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();

    let pending = tokio::spawn(async move { adapter.connect(5000).await });
    let mut syn = [0; 256];
    assert_ne!(
        timeout(Duration::from_secs(1), data_peer.read(&mut syn))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let mut byte = [0];
    assert!(
        timeout(Duration::ZERO, control_peer.read(&mut byte))
            .await
            .is_err()
    );

    lifetime.close().await.unwrap();
    assert!(pending.await.unwrap().is_err());
    assert_eq!(data_peer.read(&mut byte).await.unwrap(), 0);
    assert_eq!(control_peer.read(&mut byte).await.unwrap(), 0);
}

#[tokio::test]
async fn loss_of_data_transport_releases_control_while_handle_is_alive() {
    let (data, data_peer) = duplex(1024);
    let (control, mut control_peer) = duplex(1024);
    let (stream, lifetime) = Transport::new(data, control);
    let mut adapter = Adapter::new(
        Box::new(stream),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();
    drop(data_peer);

    assert_eq!(
        timeout(Duration::from_secs(1), control_peer.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(adapter.connect(5000).await.is_err());
    lifetime.close().await.unwrap();
}

/// Without an MSS option in the SYN, the iPhone sends 1220-byte segments however
/// large the tunnel MTU is. The patched jktcp in vendor/jktcp can advertise one;
/// USB opts in, while Wi-Fi keeps upstream's SYN.
#[tokio::test]
async fn syn_advertises_an_mss_only_when_requested() {
    for advertised in [Some(15_940), None] {
        let (transport, mut peer) = duplex(1024);
        let mut adapter = Adapter::new(
            Box::new(transport),
            Ipv6Addr::LOCALHOST.into(),
            Ipv6Addr::LOCALHOST.into(),
        );
        adapter.set_mss(16_000 - 60);
        adapter.set_advertised_mss(advertised);
        let mut adapter = adapter.to_async_handle();
        let pending = tokio::spawn(async move { adapter.connect(5000).await });

        let mut packet = [0; 256];
        let read = timeout(Duration::from_secs(1), peer.read(&mut packet))
            .await
            .unwrap()
            .unwrap();
        // A 40-byte IPv6 header, then TCP with its data offset in the high nibble of byte 12.
        let tcp = &packet[40..read];
        assert_eq!(tcp[13] & 0x02, 0x02, "SYN flag");
        let options = &tcp[20..usize::from(tcp[12] >> 4) * 4];
        assert_eq!(options.first() == Some(&2), advertised.is_some());
        if let Some(mss) = advertised {
            let [high, low] = mss.to_be_bytes();
            assert_eq!(&options[..4], [2, 4, high, low]);
        }
        assert!(options.windows(2).any(|option| option == [3, 3]));
        pending.abort();
    }
}
