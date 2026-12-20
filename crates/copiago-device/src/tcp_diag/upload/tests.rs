use super::*;
use idevice::Idevice;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

/// Exercise the pinned mounter protocol. Stop at different I/O boundaries, including
/// local backpressure after ReceiveBytesAck but before even one body chunk is enqueued.
#[tokio::test(start_paused = true)]
async fn upload_phase_tracks_actual_mounter_io() {
    let image = vec![0x55; 128 * 1024];
    for expected in [
        "send_request",
        "read_receive_bytes_ack",
        "write_image",
        "read_complete",
    ] {
        let (client, mut peer) = duplex(128);
        let phase = Arc::<UploadPhase>::default();
        let io = Observed {
            stream: client,
            phase: phase.clone(),
        };
        let mut mounter = ImageMounter::new(Idevice::new(Box::new(io), "test"));
        phase.start();
        let peer_script = async {
            if expected == "send_request" {
                return;
            }
            let n = peer.read_u32().await.unwrap() as usize;
            let mut request = vec![0; n];
            peer.read_exact(&mut request).await.unwrap();
            if expected == "read_receive_bytes_ack" {
                return;
            }
            let mut ack = plist::Dictionary::new();
            ack.insert("Status".into(), "ReceiveBytesAck".into());
            let mut msg = Vec::new();
            plist::to_writer_binary(&mut msg, &ack).unwrap();
            peer.write_u32(msg.len() as u32).await.unwrap();
            peer.write_all(&msg).await.unwrap();
            if expected == "read_complete" {
                let mut body = vec![0; image.len()];
                peer.read_exact(&mut body).await.unwrap();
                assert_eq!(body, image);
            }
        };
        let upload = mounter.upload_image("Personalized", &image, vec![1; 256]);
        let (_, deadline) = tokio::join!(peer_script, timeout(Duration::from_secs(1), upload));
        assert!(deadline.is_err());
        assert_eq!(phase.label(), expected);
    }
}
