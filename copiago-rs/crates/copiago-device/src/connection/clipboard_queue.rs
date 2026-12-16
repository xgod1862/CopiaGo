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

    pub(super) fn send_push(&self, clip: Clip, id: Option<u64>) -> Result<(), PasteboardError> {
        let bytes = charge(&clip);
        let mut pending = self.pending.borrow_mut();
        if bytes > self.limit - pending.bytes {
            return Err(PasteboardError::PushBusy);
        }
        pending.commands.push_back(DeviceCommand::Push(clip, id));
        pending.bytes += bytes;
        self.incoming.notify_one();
        Ok(())
    }

    // ActiveSession limits file commands to one outstanding request separately.
    pub(super) fn send_offer(&self, offer: FileOffer, id: u64) {
        self.pending
            .borrow_mut()
            .commands
            .push_back(DeviceCommand::FetchOffer(offer, id));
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
        if let DeviceCommand::Push(clip, _) = &command {
            // The active SET owns this item, so its storage is no longer queued.
            pending.bytes -= charge(clip);
        }
        Some(command)
    }
}

fn charge(clip: &Clip) -> usize {
    // Account for retained allocations. A minimum charge also limits queue
    // metadata growth when the host submits many tiny copies.
    let payload = match clip {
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

    #[tokio::test]
    async fn enforces_waiting_byte_budget_and_releases_it_when_a_copy_starts() {
        let queue = ClipboardQueue::new(4096);
        let mut bytes = Vec::with_capacity(3500);
        bytes.push(1);
        let image = Clip::Image {
            bytes,
            uti: "public.png".into(),
        };
        queue.send_push(image, None).unwrap();
        assert_eq!(
            queue.send_push(Clip::Text("next".into()), None),
            Err(PasteboardError::PushBusy),
        );
        assert!(
            matches!(queue.recv(false).await, DeviceCommand::Push(Clip::Image { bytes, .. }, None) if bytes == [1])
        );
        queue.send_push(Clip::Text("next".into()), None).unwrap();
        assert!(
            matches!(queue.recv(false).await, DeviceCommand::Push(Clip::Text(text), None) if text == "next")
        );
    }

    #[tokio::test]
    async fn deferred_clipboard_traffic_allows_only_the_upload_lane_to_advance() {
        let queue = ClipboardQueue::new(2048);
        queue
            .send_push(Clip::Text("first".into()), Some(1))
            .unwrap();
        queue
            .send_push(Clip::Text("second".into()), Some(2))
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
