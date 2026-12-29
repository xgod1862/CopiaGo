//! One WIC conversion at a time. Only the newest unstarted request for each
//! destination is retained. The UI owns all decisions to publish or send.
use std::{collections::VecDeque, io, sync::mpsc, thread, time::Instant};

use copiago_core::{
    history::Source,
    settings::{SettingsChange, SyncKind},
};

use super::Host;
use crate::window::WindowWaker;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Phone(i64),
    UseLatest(i64),
    File(i64, u64),
    HeldHistory(i64),
    Relay(i64),
    CopyHistory,
    ReadWindows,
    /// A paused copy has no automatic recipients. A new send after resume
    /// must not cancel its already captured local history during decoding.
    PausedHistory,
    /// File paths are already captured. Finish their PC history independently
    /// of phone copies, disconnections or changes to automatic delivery.
    PcGroupHistory,
    SendHistory,
    /// A local file selection survives a lost session. Its original
    /// recipients must be checked again when the worker returns.
    SelectFiles,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PendingCopy {
    pub sequence: u32,
    revision: Option<u64>,
}

type Work<T> = Box<dyn FnOnce() -> T + Send>;
type Completion = Box<dyn FnOnce(&mut Host<'_>, Instant) + Send>;
pub(super) type Images = Queue<Completion>;

pub(super) struct Queue<T> {
    wake: WindowWaker,
    running: Option<(Option<Operation>, mpsc::Receiver<T>)>,
    waiting: VecDeque<(Operation, Work<T>)>,
    copy_revision: u64,
    pull_revision: u64,
    relay_revision: u64,
    group_revision: u64,
    phone_history: u64,
    pc_history: u64,
}

impl<T: Send + 'static> Queue<T> {
    pub(super) fn new(wake: WindowWaker) -> Self {
        Self {
            wake,
            running: None,
            waiting: VecDeque::new(),
            copy_revision: 0,
            pull_revision: 0,
            relay_revision: 0,
            group_revision: 0,
            phone_history: 0,
            pc_history: 0,
        }
    }

    /// Discard any late result before process exit so its temporary files
    /// run their destructors, including cancelled conversions still in flight.
    pub(super) fn shutdown(&mut self) {
        self.waiting.clear();
        if let Some((_, receiver)) = self.running.take() {
            drop(receiver.recv());
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.running.is_some() || !self.waiting.is_empty()
    }

    /// Two pending writes can observe the same Windows clipboard sequence.
    /// Reserve the next publication as soon as a copy or transfer is accepted.
    /// Older file jobs still need their completion to release the active offer.
    pub(super) fn begin_copy(&mut self, sequence: u32) -> PendingCopy {
        self.cancel(Operation::CopyHistory);
        self.copy_revision = self.copy_revision.wrapping_add(1);
        PendingCopy {
            sequence,
            revision: Some(self.copy_revision),
        }
    }

    /// A phone read may have started before the click but not yet reached the
    /// UI. Reserve both the observation order and the Windows sequence now.
    pub(super) fn begin_manual_copy(
        &mut self,
        sync: &mut crate::clipboard::ClipboardSync,
        sequence: u32,
    ) -> PendingCopy {
        sync.admit_copy(Instant::now());
        self.begin_copy(sequence)
    }

    /// A late file may still be saved or recorded. It must neither cancel
    /// a newer manual copy nor acquire a slot to publish on completion.
    pub(super) fn begin_auto_file(
        &mut self,
        sync: &mut crate::clipboard::ClipboardSync,
        sequence: u32,
        observed_at: Instant,
    ) -> PendingCopy {
        if !sync.admit_copy(observed_at) || sync.local_copy_waiting(sequence) {
            return PendingCopy {
                sequence,
                revision: None,
            };
        }
        self.begin_copy(sequence)
    }

    pub(super) fn current_copy(&self, copy: PendingCopy, sequence: u32) -> bool {
        Some(self.copy_revision) == copy.revision
            && !crate::clipboard::superseded(copy.sequence, sequence)
    }

    /// A shared conversion may still have phone recipients after Windows pull
    /// is disabled. Re-enabling pull must not revive its old Windows write.
    pub(super) fn pull_revision(&self) -> u64 {
        self.pull_revision
    }

    /// A local paste and a relay may share the same decode. Only revoke
    /// the relay when the user disables forwarding between phones.
    pub(super) fn relay_revision(&self) -> u64 {
        self.relay_revision
    }

    pub(super) fn group_revision(&self) -> u64 {
        self.group_revision
    }

    pub(super) fn settings_changed(&mut self, change: &SettingsChange) {
        let denied =
            matches!(change, SettingsChange::PushTypes(kinds) if !kinds.contains(&SyncKind::Image));
        if matches!(change, SettingsChange::Relay(false)) || denied {
            // Shared conversions can still publish to Windows, but permission
            // to forward their result cannot survive an off/on cycle.
            self.relay_revision = self.relay_revision.wrapping_add(1);
            self.cancel_matching(|op| matches!(op, Operation::Relay(_)));
        }
        if matches!(change, SettingsChange::Push(false)) || denied {
            self.group_revision = self.group_revision.wrapping_add(1);
        }
        match change {
            SettingsChange::AllHistory(false) => {
                self.invalidate_history(Source::Phone);
                self.invalidate_history(Source::Pc);
            }
            SettingsChange::History(false) => self.invalidate_history(Source::Phone),
            SettingsChange::PcHistory(false) => self.invalidate_history(Source::Pc),
            SettingsChange::Pull(false) => self.pull_revision = self.pull_revision.wrapping_add(1),
            // Both Windows and relay require permission to receive images.
            SettingsChange::PullTypes(types) if !types.contains(&SyncKind::Image) => {
                self.cancel_matching(|op| matches!(op, Operation::Phone(_) | Operation::Relay(_)));
            }
            // Toggling group sends must not cancel history or grant permission
            // for an image selection that was copied before the change.
            SettingsChange::PushImageFiles(_) => {
                self.group_revision = self.group_revision.wrapping_add(1)
            }
            SettingsChange::Push(_)
            | SettingsChange::PushTypes(_)
            | SettingsChange::PushMarked(_) => self.cancel(Operation::ReadWindows),
            _ => {}
        }
    }

    pub(super) fn history_revision(&self, source: Source) -> u64 {
        match source {
            Source::Phone => self.phone_history,
            Source::Pc => self.pc_history,
        }
    }

    /// A clear or opt-out invalidates only the history side effect. Clipboard
    /// publication and automatic sends still belong to the current copy.
    pub(super) fn invalidate_history(&mut self, source: Source) {
        let revision = match source {
            Source::Phone => {
                self.cancel_matching(|op| matches!(op, Operation::HeldHistory(_)));
                &mut self.phone_history
            }
            Source::Pc => &mut self.pc_history,
        };
        *revision = revision.wrapping_add(1);
    }

    /// A Windows image may still be needed by PC history. Its send side is
    /// guarded separately by the epoch captured before the read.
    pub(super) fn cancel_automatic(&mut self) {
        self.cancel_matching(|op| {
            matches!(
                op,
                Operation::Phone(_) | Operation::HeldHistory(_) | Operation::Relay(_)
            )
        });
    }

    pub(super) fn cancel(&mut self, op: Operation) {
        self.cancel_matching(|queued| queued == op);
    }

    pub(super) fn cancel_matching(&mut self, matches_op: impl Fn(Operation) -> bool) {
        self.waiting.retain(|(queued, _)| !matches_op(*queued));
        if let Some((active, _)) = &mut self.running
            && active.is_some_and(matches_op)
        {
            // Keep the receiver until WIC finishes so no second decoder can start.
            *active = None;
        }
    }

    fn push(&mut self, op: Operation, work: Work<T>) {
        if matches!(op, Operation::PausedHistory | Operation::PcGroupHistory) {
            // A running read may already own the bytes. Only an unstarted
            // read must be replaced, as it can no longer capture that copy.
            self.waiting.retain(|(queued, _)| *queued != op);
        } else {
            self.cancel(op);
        }
        self.waiting.push_back((op, work));
    }

    fn poll(&mut self) -> Result<Option<T>, (Operation, io::Error)> {
        if let Some((active, rx)) = &self.running {
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                other => other,
            };
            let current = *active;
            self.running = None;
            if let Some(op) = current {
                return result.map(Some).map_err(|e| (op, io::Error::other(e)));
            }
            drop(result);
        }
        if let Some((op, work)) = self.waiting.pop_front() {
            let (tx, rx) = mpsc::channel();
            let wake = self.wake;
            thread::Builder::new()
                .name("clipboard-image".into())
                .spawn(move || {
                    if tx.send(work()).is_ok() {
                        wake.wake();
                    }
                })
                .map_err(|e| (op, e))?;
            self.running = Some((Some(op), rx));
        }
        Ok(None)
    }
}

impl Images {
    pub(super) fn submit<T: Send + 'static>(
        &mut self,
        op: Operation,
        prepare: impl FnOnce() -> T + Send + 'static,
        finish: impl FnOnce(&mut Host<'_>, T, Instant) + Send + 'static,
    ) {
        self.push(
            op,
            Box::new(move || {
                let result = prepare();
                Box::new(move |host, now| finish(host, result, now))
            }),
        );
    }

    pub(super) fn cancel_phone(&mut self, key: i64) {
        self.cancel(Operation::UseLatest(key));
        self.cancel_observation(key);
    }

    /// A late file description may replace the automatic observation, not a
    /// tray copy already taken by the user. Clipboard order is checked on publish.
    pub(super) fn cancel_observation(&mut self, key: i64) {
        self.cancel(Operation::Phone(key));
        self.cancel(Operation::HeldHistory(key));
        self.cancel(Operation::Relay(key));
    }

    pub(super) fn phone_changed(&mut self, key: i64) {
        self.cancel_observation(key);
        // A slow PC conversion must not send the previous image back over a
        // newer phone copy, even before that copy reaches the Windows clipboard.
        self.cancel(Operation::ReadWindows);
    }

    pub(super) fn cancel_session(&mut self, key: i64) {
        self.cancel_phone(key);
        self.cancel(Operation::ReadWindows);
        self.cancel(Operation::SendHistory);
    }
}

impl Host<'_> {
    pub(super) fn poll_images(&mut self, now: Instant) -> bool {
        self.prepare_preview(now);
        let mut changed = false;
        while self.images.pending() {
            match self.images.poll() {
                Ok(None) => break,
                Ok(Some(finish)) => finish(self, now),
                Err((op, error)) => {
                    super::report_error("image_worker", &error);
                    if let Operation::File(key, id) = op {
                        // A failed worker must not leave a completed transfer
                        // blocking every subsequent offer from this device.
                        self.with_phone(key, |host| {
                            host.on_file_result(
                                id,
                                Err(copiago_device::FileTransferError::Destination),
                            )
                        });
                    }
                    self.set_status(
                        copiago_core::i18n::message!("图片处理失败，请重新复制"),
                        copiago_ui::history::StatusTone::Warning,
                    );
                }
            }
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn next<T: Send + 'static>(queue: &mut Queue<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(item) = queue.poll().unwrap() {
                return item;
            }
            assert!(queue.pending() && start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn next_paused_image_only_supersedes_unstarted_history_reads() {
        let mut queue = Queue::new(WindowWaker::default());
        queue.push(Operation::PausedHistory, Box::new(|| 1));
        assert_eq!(queue.poll().unwrap(), None);
        queue.push(Operation::PausedHistory, Box::new(|| panic!("stale read")));
        queue.push(Operation::PausedHistory, Box::new(|| 3));
        assert_eq!(next(&mut queue), 1);
        assert_eq!(next(&mut queue), 3);
        assert!(!queue.pending());
    }

    #[test]
    fn resumed_copy_keeps_captured_paused_history_but_clear_invalidates_it() {
        for clear in [false, true] {
            let mut queue = Queue::new(WindowWaker::default());
            let revision = queue.history_revision(Source::Pc);
            queue.push(Operation::PausedHistory, Box::new(move || revision));
            assert_eq!(queue.poll().unwrap(), None);
            queue.cancel_automatic();
            queue.cancel(Operation::ReadWindows);
            queue.push(Operation::ReadWindows, Box::new(|| 99));
            if clear {
                queue.invalidate_history(Source::Pc);
            }
            assert_eq!(
                next(&mut queue) == queue.history_revision(Source::Pc),
                !clear
            );
            assert_eq!(next(&mut queue), 99);
        }
    }

    #[test]
    fn pause_invalidates_late_phone_images_across_peers_but_keeps_explicit_work_and_pc_history() {
        let mut queue = Queue::new(WindowWaker::default());
        queue.push(Operation::Phone(1), Box::new(|| 1));
        assert!(queue.poll().unwrap().is_none());
        queue.push(Operation::Relay(2), Box::new(|| 2));
        queue.push(Operation::HeldHistory(3), Box::new(|| 3));
        queue.push(Operation::ReadWindows, Box::new(|| 4));
        queue.push(Operation::SendHistory, Box::new(|| 5));
        queue.push(Operation::File(2, 6), Box::new(|| 6));
        queue.push(Operation::UseLatest(1), Box::new(|| 7));
        queue.cancel_automatic();
        assert_eq!(next(&mut queue), 4);
        assert_eq!(next(&mut queue), 5);
        assert_eq!(next(&mut queue), 6);
        assert_eq!(next(&mut queue), 7);
        assert!(!queue.pending());
    }

    #[test]
    fn taking_a_held_image_preserves_the_relay_but_rejects_late_observations() {
        use crate::clipboard::{ClipboardSync, PhoneClip};
        use copiago_core::{clip::Clip, settings::Settings};
        let mut sync = ClipboardSync::new(
            Settings {
                pull: false,
                relay: true,
                ..Default::default()
            },
            10,
        );
        let observed = Instant::now() - Duration::from_millis(2);
        let image = Clip::Image {
            bytes: vec![1],
            uti: "public.png".into(),
        };
        assert!(
            !sync
                .plan_phone_copy(&image, false, observed, false, || 10)
                .0
        );
        assert!(matches!(
            sync.receive_phone(image, false),
            PhoneClip::Hold(_)
        ));
        let mut queue = Queue::<()>::new(WindowWaker::default());
        assert!(sync.take_pending().is_some());
        let manual = queue.begin_copy(10);
        let late = queue.begin_auto_file(&mut sync, 10, observed + Duration::from_millis(1));
        assert!(!queue.current_copy(late, 10));
        assert!(queue.current_copy(manual, 10));
        assert!(sync.is_latest(observed) && sync.may_relay(SyncKind::Image));
        assert!(sync.admit_copy(Instant::now()));
        assert!(!sync.is_latest(observed));
    }

    #[test]
    fn newer_image_wins_before_a_file_has_changed_the_system_sequence() {
        for op in [
            Operation::CopyHistory,
            Operation::Phone(1),
            Operation::Phone(2),
        ] {
            let mut queue = Queue::new(WindowWaker::default());
            let (release, wait) = mpsc::channel();
            let file = queue.begin_copy(10);
            queue.push(
                Operation::File(1, 42),
                Box::new(move || {
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                    file
                }),
            );
            assert!(queue.poll().unwrap().is_none());
            let image = queue.begin_copy(10);
            queue.push(op, Box::new(move || image));
            release.send(()).unwrap();
            // Finish A to release the transfer, but only B may publish.
            let first = next(&mut queue);
            assert_eq!(first, file);
            assert!(!queue.current_copy(first, 10));
            let second = next(&mut queue);
            assert_eq!(second, image);
            assert!(queue.current_copy(second, 10));
            assert!(!queue.current_copy(second, 11));
        }
    }

    #[test]
    fn late_phone_read_cannot_cancel_or_replace_a_history_copy() {
        use crate::clipboard::{ClipboardSync, PhoneClip};
        use copiago_core::{clip::Clip, settings::Settings};

        let mut sync = ClipboardSync::new(Settings::default(), 10);
        let mut queue = Queue::new(WindowWaker::default());
        let phone_read = Instant::now() - Duration::from_millis(1);
        let pending = queue.begin_manual_copy(&mut sync, 10);
        queue.push(Operation::CopyHistory, Box::new(move || pending));
        let image = Clip::Image {
            bytes: vec![1],
            uti: "public.png".into(),
        };
        for sequence in [10, 11] {
            let (stale, relay) = sync.plan_phone_copy(&image, false, phone_read, true, || sequence);
            assert!(stale && relay.is_none());
            assert!(matches!(
                sync.receive_phone(image.clone(), stale),
                PhoneClip::Hold(_)
            ));
            if sequence == 10 {
                let copy = next(&mut queue);
                assert!(queue.current_copy(copy, 10));
                // An external copy during history decryption would instead win.
                assert!(!queue.current_copy(copy, 11));
                sync.mark_written(11);
                assert!(!sync.should_read_windows(11, true, Instant::now()));
            }
        }
        assert!(
            !sync
                .plan_phone_copy(&image, false, Instant::now(), false, || 11)
                .0
        );
    }

    #[test]
    fn a_late_automatic_file_cannot_claim_a_newer_manual_copy_slot() {
        let mut sync = crate::clipboard::ClipboardSync::new(Default::default(), 10);
        let mut queue = Queue::new(WindowWaker::default());
        let read = Instant::now() - Duration::from_millis(1);
        let manual = queue.begin_manual_copy(&mut sync, 10);
        queue.push(Operation::CopyHistory, Box::new(move || manual));
        let late = queue.begin_auto_file(&mut sync, 10, read);
        assert!(!queue.current_copy(late, 10));
        let copy = next(&mut queue);
        assert!(queue.current_copy(copy, 10));
        sync.mark_written(11);
        let late = queue.begin_auto_file(&mut sync, 11, read);
        assert!(!queue.current_copy(late, 11));
        let fresh = queue.begin_auto_file(&mut sync, 11, Instant::now());
        assert!(queue.current_copy(fresh, 11));
        let external = queue.begin_auto_file(&mut sync, 12, Instant::now());
        assert!(!queue.current_copy(external, 12));
    }

    #[test]
    fn deferred_file_preserves_sequence_until_manual_acceptance() {
        let mut queue = Queue::<()>::new(WindowWaker::default());
        let first = queue.begin_copy(7);
        let waiting = queue.begin_copy(7);
        assert!(!queue.current_copy(first, 7));
        assert!(!queue.current_copy(waiting, 8));
        let accepted = queue.begin_copy(8);
        assert!(queue.current_copy(accepted, 8));
    }

    #[test]
    fn shutdown_drops_in_flight_and_waiting_results_without_publishing() {
        let mut queue = Queue::new(WindowWaker::default());
        let (tx, rx) = mpsc::channel::<()>();
        queue.push(Operation::Phone(1), Box::new(move || tx));
        assert!(queue.poll().unwrap().is_none());
        queue.cancel(Operation::Phone(1));
        queue.push(
            Operation::CopyHistory,
            Box::new(|| panic!("started during exit")),
        );
        queue.shutdown();
        assert!(!queue.pending());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn closing_preview_skips_pending_decode_before_next_copy() {
        let mut queue = Queue::new(WindowWaker::default());
        queue.push(Operation::ReadWindows, Box::new(|| 1));
        assert!(queue.poll().unwrap().is_none());
        queue.push(Operation::Preview, Box::new(|| panic!("obsolete crop")));
        queue.cancel(Operation::Preview);
        queue.push(Operation::CopyHistory, Box::new(|| 2));
        assert_eq!(next(&mut queue), 1);
        assert_eq!(next(&mut queue), 2);
        assert!(!queue.pending());
    }

    #[test]
    fn rapid_copies_discard_running_and_intermediate_results_without_blocking_ui() {
        let ui = thread::current().id();
        let mut queue = Queue::new(WindowWaker::default());
        let (tx, rx) = mpsc::channel();
        queue.push(
            Operation::Phone(1),
            Box::new(move || {
                assert_ne!(ui, thread::current().id());
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
                1
            }),
        );
        assert_eq!(queue.poll().unwrap(), None);
        queue.push(
            Operation::Phone(1),
            Box::new(|| panic!("obsolete request started")),
        );
        queue.push(Operation::Phone(1), Box::new(|| 3));
        queue.push(Operation::ReadWindows, Box::new(|| 4));
        assert_eq!(queue.waiting.len(), 2);
        assert_eq!(queue.poll().unwrap(), None);
        tx.send(()).unwrap();
        assert_eq!(next(&mut queue), 3);
        assert_eq!(next(&mut queue), 4);
        assert!(!queue.pending());
    }

    #[test]
    fn multi_device_shared_image_survives_pull_changes_while_images_remain_allowed() {
        for (change, publish) in [
            (SettingsChange::Pull(false), false),
            (SettingsChange::PullTypes(vec![SyncKind::Image]), true),
        ] {
            let mut queue = Queue::new(WindowWaker::default());
            let pending = queue.begin_copy(10);
            let pull = queue.pull_revision();
            let (release, wait) = mpsc::channel();
            queue.push(
                Operation::Phone(1),
                Box::new(move || {
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                    pending
                }),
            );
            assert!(queue.poll().unwrap().is_none());
            queue.settings_changed(&change);
            release.send(()).unwrap();
            let converted = next(&mut queue);
            // The original recipients still get one current result. Only the
            // Windows write can be withdrawn, even across an off/on cycle.
            assert!(queue.current_copy(converted, 10));
            assert_eq!(pull == queue.pull_revision(), publish);
            queue.settings_changed(&SettingsChange::Pull(true));
            assert_eq!(pull == queue.pull_revision(), publish);
            assert!(!queue.current_copy(converted, 11));
            assert!(!queue.pending());
        }
    }

    #[test]
    fn group_opt_out_preserves_local_history_work_without_replaying_the_group() {
        let mut q = Queue::new(WindowWaker::default());
        let revision = q.group_revision();
        let history = q.history_revision(Source::Pc);
        q.push(Operation::ReadWindows, Box::new(|| ()));
        q.settings_changed(&SettingsChange::PushImageFiles(false));
        q.settings_changed(&SettingsChange::PushImageFiles(true));
        assert_ne!(revision, q.group_revision());
        assert_eq!(history, q.history_revision(Source::Pc));
        assert!(q.pending());
    }

    #[test]
    fn re_enabling_relay_cannot_forward_a_pending_local_decode() {
        let mut q = Queue::new(WindowWaker::default());
        let relay = q.relay_revision();
        let pull = q.pull_revision();
        q.push(Operation::Phone(1), Box::new(|| ()));
        q.push(Operation::Relay(2), Box::new(|| ()));
        q.settings_changed(&SettingsChange::Relay(false));
        q.settings_changed(&SettingsChange::Relay(true));
        assert_ne!(relay, q.relay_revision());
        assert_eq!(pull, q.pull_revision());
        assert_eq!(q.waiting.len(), 1);
        assert_eq!(q.waiting[0].0, Operation::Phone(1));
    }

    #[test]
    fn revoking_image_push_during_shared_conversion_drops_only_the_relay() {
        let mut q = Queue::new(WindowWaker::default());
        let relay = q.relay_revision();
        let pull = q.pull_revision();
        for op in [
            Operation::Phone(1),
            Operation::Relay(2),
            Operation::SendHistory,
        ] {
            q.push(op, Box::new(|| ()));
        }
        q.settings_changed(&SettingsChange::PushTypes(vec![SyncKind::Text]));
        q.settings_changed(&SettingsChange::PushTypes(vec![
            SyncKind::Text,
            SyncKind::Image,
        ]));
        assert_ne!(relay, q.relay_revision());
        assert_eq!(pull, q.pull_revision());
        assert_eq!(
            q.waiting.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![Operation::Phone(1), Operation::SendHistory]
        );
    }

    #[test]
    fn multi_device_removing_image_permission_cancels_shared_and_relay_only_jobs() {
        let mut queue = Queue::new(WindowWaker::default());
        queue.push(Operation::Phone(1), Box::new(|| ()));
        queue.push(Operation::Relay(2), Box::new(|| ()));
        queue.settings_changed(&SettingsChange::PullTypes(vec![SyncKind::Text]));
        assert!(!queue.pending());
    }

    #[test]
    fn clearing_one_history_keeps_sync_and_invalidates_only_earlier_records_for_that_source() {
        for source in [Source::Phone, Source::Pc] {
            let mut queue = Queue::new(WindowWaker::default());
            let phone = queue.history_revision(Source::Phone);
            let pc = queue.history_revision(Source::Pc);
            queue.push(
                Operation::Phone(1),
                Box::new(move || (Source::Phone, phone)),
            );
            queue.push(Operation::ReadWindows, Box::new(move || (Source::Pc, pc)));
            assert!(queue.poll().unwrap().is_none());
            queue.invalidate_history(source);
            for expected in [Source::Phone, Source::Pc] {
                let (completed, revision) = next(&mut queue);
                assert_eq!(completed, expected);
                assert_eq!(
                    queue.history_revision(completed) == revision,
                    completed != source
                );
            }
            assert!(!queue.pending());
        }
    }

    #[test]
    fn clearing_pc_history_keeps_held_phone_history_until_its_own_clear() {
        let mut queue = Queue::new(WindowWaker::default());
        queue.push(Operation::HeldHistory(1), Box::new(|| ()));
        queue.invalidate_history(Source::Pc);
        assert!(queue.pending());
        queue.invalidate_history(Source::Phone);
        assert!(!queue.pending());
    }

    #[test]
    fn using_latest_keeps_the_held_image_history_job_exactly_once() {
        for stage in 0..=2 {
            let mut queue = Queue::new(WindowWaker::default());
            let (release, wait) = mpsc::channel();
            queue.push(
                Operation::HeldHistory(1),
                Box::new(move || {
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                    "history"
                }),
            );
            if stage > 0 {
                assert_eq!(queue.poll().unwrap(), None);
            }
            if stage == 2 {
                release.send(()).unwrap();
                assert_eq!(next(&mut queue), "history");
            }
            queue.push(Operation::UseLatest(1), Box::new(|| "publish"));
            if stage < 2 {
                release.send(()).unwrap();
                assert_eq!(next(&mut queue), "history");
            }
            assert_eq!(next(&mut queue), "publish");
            assert!(!queue.pending());
        }
    }

    #[test]
    fn delayed_file_observation_does_not_cancel_a_tray_copy_but_retiring_the_phone_does() {
        let mut queue = Images::new(WindowWaker::default());
        queue.submit(Operation::UseLatest(1), || (), |_, _, _| {});
        queue.submit(Operation::Relay(1), || (), |_, _, _| {});
        queue.cancel_observation(1);
        assert_eq!(queue.waiting.len(), 1);
        assert_eq!(queue.waiting[0].0, Operation::UseLatest(1));
        queue.cancel_phone(1);
        assert!(!queue.pending());
    }

    #[test]
    fn captured_pc_group_survives_a_phone_copy_or_disabling_push() {
        let mut queue = Images::new(WindowWaker::default());
        let original = queue.group_revision();
        let history = queue.history_revision(Source::Pc);
        queue.submit(Operation::PcGroupHistory, || (), |_, _, _| {});
        queue.phone_changed(1);
        queue.cancel_session(1);
        queue.settings_changed(&SettingsChange::Push(false));
        queue.settings_changed(&SettingsChange::Push(true));
        assert!(queue.pending());
        assert_ne!(original, queue.group_revision());
        assert_eq!(history, queue.history_revision(Source::Pc));
        queue.invalidate_history(Source::Pc);
        assert_ne!(history, queue.history_revision(Source::Pc));
    }

    #[test]
    fn a_new_phone_copy_prevents_an_older_windows_image_from_being_pushed_back() {
        let mut queue = Images::new(WindowWaker::default());
        queue.submit(Operation::ReadWindows, || (), |_, _, _| {});
        queue.submit(Operation::Phone(1), || (), |_, _, _| {});
        queue.submit(Operation::HeldHistory(1), || (), |_, _, _| {});
        queue.phone_changed(1);
        assert!(!queue.pending());
    }

    #[test]
    fn multi_device_retiring_phone_does_not_drop_sibling_image_or_history() {
        let mut queue = Images::new(WindowWaker::default());
        for key in [1, 2] {
            for op in [
                Operation::Phone(key),
                Operation::HeldHistory(key),
                Operation::Relay(key),
            ] {
                queue.submit(op, || (), |_, _, _| {});
            }
        }
        queue.cancel_phone(1);
        assert_eq!(queue.waiting.len(), 3);
        queue.invalidate_history(Source::Phone);
        assert_eq!(queue.waiting.len(), 2);
        assert!(queue.waiting[0].0 == Operation::Phone(2));
        assert!(queue.waiting[1].0 == Operation::Relay(2));
    }

    #[test]
    fn session_change_preserves_local_copies_and_file_selections() {
        let mut queue = Images::new(WindowWaker::default());
        for op in [
            Operation::Phone(1),
            Operation::HeldHistory(1),
            Operation::ReadWindows,
            Operation::SendHistory,
            Operation::CopyHistory,
            Operation::SelectFiles,
        ] {
            queue.submit(op, || (), |_, _, _| {});
        }
        queue.cancel_session(1);
        assert_eq!(queue.waiting.len(), 2);
        assert!(queue.waiting[0].0 == Operation::CopyHistory);
        assert!(queue.waiting[1].0 == Operation::SelectFiles);
    }

    #[test]
    #[ignore = "native WIC throughput check with a generated 12-megapixel photo"]
    fn large_photo_does_not_block_the_pump() {
        use crate::window::{WM_APP_TRAY, Window, WindowEvent};
        use copiago_win::tray::TrayAction;
        use copiago_win::{
            clipboard::PreparedImage,
            image::{BgraImage, encode_png},
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
        let bytes =
            encode_png(&BgraImage::from_bgra(4000, 3000, vec![0x99; 48_000_000]).unwrap()).unwrap();
        let window = Window::new_gui().unwrap();
        let mut queue = Queue::new(window.waker());
        let started = Instant::now();
        queue.push(
            Operation::Phone(1),
            Box::new(move || {
                let staged = PreparedImage::in_memory(&bytes);
                let preview = super::super::sync::prepare_thumbnail(&bytes, true).unwrap();
                assert!(!preview.is_empty());
                staged
            }),
        );
        assert!(queue.poll().unwrap().is_none());
        let queued = started.elapsed();
        let mut ticks = 0;
        loop {
            if let Some(result) = queue.poll().unwrap() {
                result.unwrap();
                break;
            }
            // SAFETY: The hidden test HWND lives on this thread. This is the
            // same scalar action posted by the tray callback in production.
            let posted = unsafe {
                PostMessageW(
                    window.handle(),
                    WM_APP_TRAY,
                    TrayAction::OpenHistory as usize,
                    0,
                )
            };
            assert_ne!(posted, 0);
            assert!(matches!(
                window.next_event().unwrap(),
                Some(WindowEvent::Tray(TrayAction::OpenHistory, 0))
            ));
            ticks += 1;
            assert!(started.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(ticks > 0);
        eprintln!(
            "12 MP: queued={queued:?} total={:?} pump ticks={ticks}",
            started.elapsed()
        );
    }
}
