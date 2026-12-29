use std::{cell::RefCell, collections::VecDeque, mem::size_of};

use copiago_core::clip::{Clip, FileOffer};
use tokio::sync::Notify;

use crate::{DeviceCommand, PasteboardError};

/// Session-local FIFO for clipboard commands waiting behind active pasteboard I/O.
pub(super) struct ClipboardQueue {
    limit: usize,
    pending: RefCell<Pending>,
    incoming: Notify,
}

#[derive(Default)]
struct Pending {
    commands: VecDeque<DeviceCommand>,
    // The upload lane can run while a clipboard write is deferred. Keep its
    // sole request reachable so cancellation promptly releases the read lock.
    upload: Option<DeviceCommand>,
    bytes: usize,
}

impl ClipboardQueue {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            pending: RefCell::default(),
            incoming: Notify::new(),
        }
    }

    pub(super) fn send_push(
        &self,
        mut clip: Clip,
        id: Option<u64>,
        guard: Option<crate::PushGuard>,
    ) -> Result<(), PasteboardError> {
        release_cancelled(&mut clip, guard.as_ref());
        let bytes = charge(&clip);
        let mut pending = self.pending.borrow_mut();
        if matches!(clip, Clip::OutboundFile { .. }) || bytes > self.limit - pending.bytes {
            // Keep the command and its minimum charge. The writer still owes a
            // cancellation reply in FIFO order, even behind a slow SET.
            let mut freed = 0;
            for command in &mut pending.commands {
                freed += match command {
                    DeviceCommand::Push(queued, _) => release_cancelled(queued, None),
                    DeviceCommand::GuardedPush(queued, _, guard) => {
                        release_cancelled(queued, Some(guard))
                    }
                    _ => 0,
                };
            }
            pending.bytes -= freed;
        }
        if bytes > self.limit - pending.bytes {
            return Err(PasteboardError::PushBusy);
        }
        pending.commands.push_back(match guard {
            Some(guard) => DeviceCommand::GuardedPush(clip, id, guard),
            None => DeviceCommand::Push(clip, id),
        });
        pending.bytes += bytes;
        self.incoming.notify_one();
        Ok(())
    }

    // ActiveSession limits file commands to one outstanding request separately.
    pub(super) fn send_offer(
        &self,
        offer: FileOffer,
        id: u64,
        epoch: u64,
        folder: Option<std::path::PathBuf>,
        auto: Option<crate::SyncEpoch>,
    ) {
        self.pending
            .borrow_mut()
            .commands
            .push_back(DeviceCommand::FetchOffer {
                offer,
                id,
                target: epoch,
                folder,
                auto,
            });
        self.incoming.notify_one();
    }

    pub(super) fn send_upload(&self, upload: crate::Upload, id: u64) {
        let mut pending = self.pending.borrow_mut();
        debug_assert!(pending.upload.is_none());
        pending.upload = Some(DeviceCommand::Upload(upload, id));
        self.incoming.notify_one();
    }

    pub(super) async fn recv(&self, upload_only: bool) -> DeviceCommand {
        loop {
            if let Some(command) = self.pop(upload_only) {
                return command;
            }
            self.incoming.notified().await;
        }
    }

    fn pop(&self, upload_only: bool) -> Option<DeviceCommand> {
        let mut pending = self.pending.borrow_mut();
        if pending.upload.is_some() || upload_only {
            return pending.upload.take();
        }
        let command = pending.commands.pop_front()?;
        if let DeviceCommand::Push(clip, _) | DeviceCommand::GuardedPush(clip, ..) = &command {
            // The active SET owns this item, so its storage is no longer queued.
            pending.bytes -= charge(clip);
        }
        Some(command)
    }
}

fn release_cancelled(clip: &mut Clip, guard: Option<&crate::PushGuard>) -> usize {
    if guard.is_some_and(crate::PushGuard::cancelled)
        && matches!(clip, Clip::Images(_) | Clip::Image { .. })
    {
        // Keep the guard and the FIFO reply, but let the newer image use this budget.
        let before = charge(clip);
        *clip = Clip::Images(Vec::new());
        return before - charge(clip);
    }
    if matches!(clip, Clip::OutboundFile { write, bytes, .. } if write.cancelled() && bytes.capacity() != 0)
    {
        let before = charge(clip);
        if let Clip::OutboundFile { bytes, .. } = clip {
            *bytes = Vec::new();
        }
        return before - charge(clip);
    }
    0
}

fn charge(clip: &Clip) -> usize {
    // Account for retained allocations. A minimum charge also limits queue
    // metadata growth when the host submits many tiny copies.
    let payload = match clip {
        Clip::Images(items) => {
            items.capacity() * size_of::<copiago_core::clip::ImageItem>()
                + items
                    .iter()
                    .map(|item| item.bytes.capacity() + item.uti.capacity())
                    .sum::<usize>()
        }
        Clip::Text(text) => text.capacity(),
        Clip::OutboundFile { bytes, .. } => bytes.capacity(),
        Clip::Image { bytes, uti } => bytes.capacity() + uti.capacity(),
        Clip::File(offer) => {
            offer.name.capacity()
                + offer.uti.capacity()
                + offer.data.as_ref().map_or(0, Vec::capacity)
                + offer
                    .change
                    .as_ref()
                    .and_then(|change| change.nonce.as_ref())
                    .map_or(0, Vec::capacity)
        }
    };
    (payload + size_of::<Clip>()).max(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_files_release_payload_budget_without_losing_fifo_replies() {
        use copiago_core::clip::{FileDelivery, FileWrite};
        let file = |write| Clip::OutboundFile {
            bytes: vec![7; 4096],
            write,
            delivery: FileDelivery::Zip,
        };
        let queue = ClipboardQueue::new(2 * charge(&file(FileWrite::default())) + 2048);
        for id in 1..=2 {
            let write = FileWrite::default();
            queue
                .send_push(file(write.clone()), Some(id), None)
                .unwrap();
            assert!(write.cancel());
        }
        assert!(queue.pop(true).is_none());
        queue
            .send_push(file(FileWrite::default()), Some(3), None)
            .unwrap();
        for id in 1..=3 {
            let Some(DeviceCommand::Push(Clip::OutboundFile { bytes, write, .. }, Some(actual))) =
                queue.pop(false)
            else {
                panic!("missing queued file")
            };
            assert_eq!(actual, id);
            assert_eq!(write.cancelled(), id != 3);
            assert_eq!(bytes.capacity(), if id == 3 { 4096 } else { 0 });
        }
        assert_eq!(queue.pending.borrow().bytes, 0);
    }

    #[test]
    fn cancelled_images_release_their_budget_but_keep_their_guard_and_reply_slot() {
        let queue = ClipboardQueue::new(8192);
        let image = || Clip::Image {
            bytes: vec![7; 6000],
            uti: "public.png".into(),
        };
        let old = crate::PushGuard::image(None);
        queue
            .send_push(image(), Some(1), Some(old.clone()))
            .unwrap();
        old.cancel_image();
        queue
            .send_push(image(), Some(2), Some(crate::PushGuard::image(None)))
            .unwrap();
        for id in 1..=2 {
            let Some(DeviceCommand::GuardedPush(clip, Some(actual), guard)) = queue.pop(false)
            else {
                panic!("lost image reply slot")
            };
            assert_eq!(actual, id);
            assert_eq!(guard.cancelled(), id == 1);
            assert_eq!(clip == image(), id == 2);
        }
        assert_eq!(queue.pending.borrow().bytes, 0);
    }

    #[tokio::test]
    async fn enforces_waiting_byte_budget_and_releases_it_when_a_copy_starts() {
        let queue = ClipboardQueue::new(4096);
        let mut bytes = Vec::with_capacity(3500);
        bytes.push(1);
        let image = Clip::Image {
            bytes,
            uti: "public.png".into(),
        };
        queue.send_push(image, None, None).unwrap();
        assert_eq!(
            queue.send_push(Clip::Text("next".into()), None, None),
            Err(PasteboardError::PushBusy),
        );
        assert!(
            matches!(queue.recv(false).await, DeviceCommand::Push(Clip::Image { bytes, .. }, None) if bytes == [1])
        );
        queue
            .send_push(Clip::Text("next".into()), None, None)
            .unwrap();
        assert!(
            matches!(queue.recv(false).await, DeviceCommand::Push(Clip::Text(text), None) if text == "next")
        );
    }

    #[tokio::test]
    async fn deferred_clipboard_traffic_allows_only_the_upload_lane_to_advance() {
        let queue = ClipboardQueue::new(2048);
        queue
            .send_push(Clip::Text("first".into()), Some(1), None)
            .unwrap();
        queue
            .send_push(Clip::Text("second".into()), Some(2), None)
            .unwrap();
        assert!(queue.pop(true).is_none());
        let (stop, cancel) = tokio::sync::oneshot::channel();
        let upload = crate::Upload {
            target_epoch: 0,
            source: crate::UploadSource::Single {
                file: std::fs::File::open(std::env::current_exe().unwrap()).unwrap(),
                name: "sample".into(),
                size: 123,
                receipt: None,
            },
            cancel,
        };
        queue.send_upload(upload, 3);
        drop(stop);
        let DeviceCommand::Upload(task, 3) = queue.recv(true).await else {
            panic!()
        };
        assert!(task.cancel.await.is_err());
        for i in [1, 2] {
            assert!(matches!(queue.recv(false).await, DeviceCommand::Push(_, Some(id)) if id == i));
        }
        assert_eq!(queue.pending.borrow().bytes, 0);
    }
}
