//! Windows-side routing experiment. Only the phone endpoints and OS sequence
//! numbers are simulated. No system clipboard, user data or phones are touched.
use super::*;
use copiago_win::image::png_for_device;

struct Phone {
    sync: ClipboardSync,
    tx: mpsc::Sender<DeviceCommand>,
    rx: mpsc::Receiver<DeviceCommand>,
}

fn connected() -> ClipboardSync {
    let mut sync = ClipboardSync::new(
        Settings {
            push: true,
            ..Settings::default()
        },
        10,
    );
    sync.connected(true);
    sync
}

fn phones() -> [Phone; 3] {
    std::array::from_fn(|_| {
        let (tx, rx) = mpsc::channel(1);
        Phone {
            sync: connected(),
            tx,
            rx,
        }
    })
}

// None means a local Windows copy already allowed by classify_windows.
// For a phone copy, route the original event, never a Windows read-back.
fn distribute(phones: &mut [Phone], from: Option<usize>, relay: bool, clip: Clip) -> Vec<usize> {
    if from.is_some() && !relay {
        return vec![];
    }
    let outgoing = match clip {
        Clip::Text(_) => clip,
        Clip::Image { bytes, .. } => Clip::Image {
            bytes: png_for_device(bytes).unwrap(),
            uti: "public.png".into(),
        },
        Clip::File(_) | Clip::OutboundFile { .. } => return vec![],
    };
    let mut queued = vec![];
    for (index, phone) in phones.iter_mut().enumerate() {
        if Some(index) != from
            && phone.sync.connected
            && matches!(
                phone
                    .sync
                    .queue_push(outgoing.clone(), None, false, &phone.tx),
                Ok(true)
            )
        {
            queued.push(index);
        }
    }
    queued
}

fn take(phone: &mut Phone) -> Clip {
    let DeviceCommand::Push(clip, None) = phone.rx.try_recv().unwrap() else {
        panic!("expected an automatic push");
    };
    clip
}

#[test]
fn multi_device_windows_copy_needs_per_destination_deduplication() {
    let mut windows = connected();
    let mut targets = phones();
    let copy = ClipboardCopy {
        content: ClipboardRead::Text("one".into()),
        marked: false,
    };
    assert!(windows.should_read_windows(11, true));
    let action = windows.classify_windows(copy, true).unwrap();
    assert!(action.push && action.record);

    // Control: naively calling the existing single-target method twice loses B.
    assert!(matches!(
        windows.queue_push(action.clip.clone(), None, false, &targets[0].tx),
        Ok(true)
    ));
    assert!(matches!(
        windows.queue_push(action.clip.clone(), None, false, &targets[1].tx),
        Ok(false)
    ));
    assert!(take(&mut targets[0]) == action.clip);
    assert!(targets[1].rx.is_empty());

    assert_eq!(
        distribute(&mut targets, None, false, action.clip.clone()),
        [0, 1, 2]
    );
    for phone in &mut targets {
        assert!(take(phone) == action.clip);
    }
    assert!(distribute(&mut targets, None, false, action.clip).is_empty());
}

#[test]
fn multi_device_phone_copy_goes_to_windows_with_optional_relay_and_no_bounce() {
    for relay in [false, true] {
        for from in 0..3 {
            let mut windows = connected();
            let mut targets = phones();
            let text = Clip::Text("from phone".into());
            let PhoneClip::Write(clip, SyncKind::Text) =
                targets[from].sync.receive_phone(text.clone(), false, 10)
            else {
                panic!("expected a Windows write");
            };
            windows.mark_written(11);
            assert!(!windows.should_read_windows(11, true));
            distribute(&mut targets, Some(from), relay, clip);
            for (index, phone) in targets.iter_mut().enumerate() {
                if relay && index != from {
                    assert!(take(phone) == text);
                }
                assert!(phone.rx.is_empty());
            }
        }
    }
}

#[test]
fn multi_device_busy_or_offline_peer_does_not_block_the_remaining_peer() {
    let mut targets = phones();
    targets[0].tx.try_send(DeviceCommand::Retry).unwrap();
    targets[1].sync.connected(false);
    let text = Clip::Text("available".into());
    assert_eq!(distribute(&mut targets, None, false, text.clone()), [2]);
    assert!(take(&mut targets[2]) == text);
    assert!(targets[1].rx.is_empty());
    assert!(matches!(targets[0].rx.try_recv(), Ok(DeviceCommand::Retry)));
    // A full queue must not mark the payload as sent to that peer.
    assert_eq!(distribute(&mut targets, None, false, text), [0]);
}

#[test]
fn multi_device_relay_normalizes_a_phone_photo_and_excludes_files() {
    let mut targets = phones();
    let image = Clip::Image {
        bytes: include_bytes!("../../../copiago-win/src/image/fixtures/two-colors.jpg").to_vec(),
        uti: "public.jpeg".into(),
    };
    assert_eq!(distribute(&mut targets, Some(1), true, image), [0, 2]);
    let photo = take(&mut targets[0]);
    assert!(photo == take(&mut targets[2]));
    assert!(
        matches!(photo, Clip::Image { bytes, uti } if uti == "public.png" && bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
    );
    let file = Clip::File(copiago_core::clip::FileOffer {
        name: "test.pdf".into(),
        uti: "com.adobe.pdf".into(),
        size: 1,
        change: None,
        data: Some(vec![0]),
    });
    assert!(distribute(&mut targets, Some(0), true, file).is_empty());
    assert!(targets.iter().all(|phone| phone.rx.is_empty()));
}
