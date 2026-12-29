//! Windows clipboard routing tests. Only the phone endpoints and OS sequence
//! numbers are simulated. No system clipboard, user data or phones are touched.
use super::*;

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
    let outgoing = if let Some(from) = from {
        let sync = &mut phones[from].sync;
        sync.settings.relay = relay;
        let Some(copy) = sync.relay(&clip) else {
            return vec![];
        };
        copy
    } else {
        clip
    };
    enqueue(phones, from, outgoing)
}

fn enqueue(phones: &mut [Phone], from: Option<usize>, outgoing: Clip) -> Vec<usize> {
    let keys: Vec<_> = phones
        .iter()
        .enumerate()
        .filter(|(_, p)| p.sync.connected)
        .map(|(i, _)| i)
        .collect();
    let mut queued = vec![];
    fan_out(outgoing, keys, from, |index, copy| {
        let phone = &mut phones[index];
        if matches!(
            phone.sync.queue_push(copy, None, false, &phone.tx),
            Ok(true)
        ) {
            queued.push(index);
        }
    });
    queued
}

fn take(phone: &mut Phone) -> Clip {
    let DeviceCommand::AutoPush(clip, None, _) = phone.rx.try_recv().unwrap() else {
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
                targets[from].sync.receive_phone(text.clone(), false)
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
fn relay_reuses_the_windows_png_only_for_automatic_pull() {
    let mut sync = connected();
    sync.settings.relay = true;
    sync.settings.pull = true;
    let bytes = include_bytes!("../../../copiago-win/src/image/fixtures/two-colors.heic");
    assert!(sync.share_image_write());
    // Exercise the same relay extraction without touching the user's paste directory.
    let mut staged = PreparedImage::in_memory(bytes);
    let copy = image_relay(&mut staged, bytes, sync.share_image_write()).unwrap();
    sync.settings.pull = false;
    assert!(!sync.share_image_write());
    assert!(sync.may_relay(SyncKind::Image));
    let mut targets = phones();
    assert_eq!(enqueue(&mut targets[..2], Some(0), copy), [1]);
    assert!(targets[0].rx.is_empty());
    let Clip::Image { bytes: sent, uti } = take(&mut targets[1]) else {
        panic!("missing relay")
    };
    assert_eq!(uti, "public.png");
    staged
        .as_mut()
        .unwrap()
        .with_png(|png| assert_eq!(png, sent))
        .unwrap();
    sync.settings.pull = true;
    sync.settings.relay = false;
    assert!(!sync.share_image_write());
    assert!(!sync.may_relay(SyncKind::Image));
    assert!(image_relay(&mut staged, bytes, sync.share_image_write()).is_none());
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

#[test]
fn multi_device_reconnect_or_late_read_cannot_overwrite_a_newer_copy() {
    let mut sync = connected();
    sync.settings.relay = true;
    let early = std::time::Instant::now();
    let late = early + std::time::Duration::from_millis(20);
    assert!(sync.admit_copy(late));
    assert!(!sync.admit_copy(early));
    sync.mark_written(12);
    let clip = Clip::Text("old".into());
    assert!(matches!(
        sync.plan_phone_copy(&clip, true, late, true, || 12),
        (true, None)
    ));
    assert!(matches!(
        sync.receive_phone(clip.clone(), true),
        PhoneClip::Hold(_)
    ));
    sync.settings.push_types.clear();
    assert!(sync.relay(&clip).is_none());
}

#[test]
fn multi_device_unhandled_windows_copy_blocks_phone_write_and_relay() {
    let mut sync = ClipboardSync::new(Settings::default(), 10);
    sync.settings.relay = true;
    let clip = Clip::Text("phone".into());
    let start = std::time::Instant::now();
    // The previous phone's own write is not a new local copy.
    sync.mark_written(11);
    assert!(
        matches!(sync.plan_phone_copy(&clip, false, start, true, || 11), (false, Some(ref sent)) if sent == &clip)
    );
    // Sequence 12 changed while this event was in progress. Its Windows
    // notification is still waiting. Neither Windows nor B should receive it.
    assert!(matches!(
        sync.plan_phone_copy(&clip, false, start, true, || 12),
        (true, None)
    ));
    assert!(!sync.should_read_windows(12, false));
    let earlier = start - std::time::Duration::from_millis(1);
    assert!(matches!(
        sync.plan_phone_copy(&clip, false, earlier, true, || 12),
        (true, None)
    ));
    assert!(
        matches!(sync.plan_phone_copy(&clip, false, std::time::Instant::now(), true, || 12), (false, Some(ref sent)) if sent == &clip)
    );
}

#[test]
fn pc_image_files_respect_explicit_consent_type_and_pause_independently_of_history() {
    let mut sync = connected();
    assert!(!sync.auto_push_images());
    sync.settings.push_image_files = true;
    assert!(sync.auto_push_images());
    sync.settings.pc_history = true;
    sync.settings.push_types = vec![SyncKind::Text];
    assert!(!sync.auto_push_images());
    sync.settings.push_types = vec![SyncKind::Image];
    assert!(sync.auto_push_images());
    let pause = copiago_device::SyncControl::default();
    pause.set_paused(true);
    sync.set_epoch(pause.current(), 22);
    assert!(!sync.auto_push_images());
    sync.connected(false);
    pause.set_paused(false);
    sync.set_epoch(pause.current(), 23);
    assert!(!sync.auto_push_images());
}

#[test]
fn image_group_fans_out_as_one_item_without_returning_to_the_origin() {
    let mut targets = phones();
    let item = copiago_core::clip::ImageItem {
        bytes: vec![1, 2, 3],
        uti: "public.png".into(),
    };
    let group = Clip::Images(vec![item.clone(), item]);
    assert_eq!(enqueue(&mut targets, Some(1), group.clone()), vec![0, 2]);
    assert!(targets[1].rx.is_empty());
    for index in [0, 2] {
        assert!(take(&mut targets[index]) == group);
        assert!(targets[index].rx.is_empty());
    }
    assert!(enqueue(&mut targets, Some(1), group).is_empty());
}
