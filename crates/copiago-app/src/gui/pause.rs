//! Apply the same automatic-sync boundary to every recipient, including phones
//! that aren't currently selected or connected.
use std::time::Instant;

use copiago_core::{diagnostic, i18n::message};
use copiago_ui::history::StatusTone;
use copiago_win::tray::NotificationKind;

use super::{Host, images::Operation};
use crate::pause::Pause;

impl Host<'_> {
    pub(super) fn set_pause(&mut self, policy: Pause, now: Instant) {
        if self.pause.policy == policy {
            return;
        }
        if policy == Pause::Off {
            self.window.discard_clipboard_updates();
        }
        let sequence = self.clipboard.sequence_number();
        // Observe the final copy under the paused epoch even when the menu
        // delayed its notification. The read tracks rendering under the lock.
        if policy == Pause::Off {
            if self.phone.settings.settings().pc_history {
                self.observe_windows_copy(sequence, now);
            } else {
                self.clipboard.clipboard_changed();
            }
        }
        self.pause.set(policy);
        let epoch = self.pause.control.current();
        self.clipboard_sync.set_epoch(epoch, sequence);
        self.pending_source = None;
        self.history_notice = None;
        self.images.cancel_automatic();
        if epoch.paused() {
            for key in self.online_keys() {
                self.with_phone(key, |host| host.stop_synced_photos(false));
            }
        }
        for phone in std::iter::once(&mut self.phone).chain(self.peers.values_mut()) {
            phone.outgoing.set_epoch(epoch, sequence);
            phone.pushes.stop_automatic();
            if let Some(id) = phone.offer.stop_automatic() {
                self.images.cancel(Operation::File(phone.key, id));
            }
        }
        diagnostic::event(format_args!(
            "event=sync_pause paused={} saved={}",
            epoch.paused(),
            !self.pause.storage_error
        ));
        self.report_pause_error();
        self.redraw(now);
    }

    pub(super) fn report_pause_error(&mut self) {
        if self.pause.storage_error {
            let notice = message!("无法读写暂停状态，请在重启后确认同步状态");
            self.notify(&notice, true, NotificationKind::Standard);
            self.set_status(notice, StatusTone::Warning);
        }
    }
}
