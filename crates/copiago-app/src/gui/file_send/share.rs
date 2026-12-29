//! Explicit local download, independent of pairing, recording and retries.
mod dialog;

use super::*;
use crate::gui::network::share_networks;
use crate::lan::{self, Control, Download, Event, Network};
use copiago_core::i18n::{Language, tr};

pub(in crate::gui) struct Share {
    origin: Option<HistoryOrigin<HistoryRowId>>,
    control: Control,
    worker: thread::JoinHandle<()>,
}

impl Share {
    pub(in crate::gui) fn remove_history(&self, row: Option<HistoryRowId>) -> bool {
        if !self.worker.is_finished()
            && !self.control.stopped()
            && self.origin.as_ref().is_some_and(|o| o.affected(row))
        {
            self.control.cancel();
            return true;
        }
        false
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

impl Host<'_> {
    pub(in crate::gui) fn stop_lan_share(&mut self) {
        if let Some(share) = &self.lan_share {
            share.control.cancel();
        }
    }

    pub(in crate::gui) fn start_lan_share(&mut self, request: Request<HistoryRowId>) {
        if !self.share_monitored {
            self.reject_selection(message!(
                "无法监测网络或电源变化，已禁用扫码分享。请重启应用。"
            ));
            return;
        }
        if self
            .lan_share
            .as_ref()
            .is_some_and(|s| !s.worker.is_finished())
        {
            self.share_notice(message!("请先关闭当前扫码传文件窗口"));
            return;
        }
        let language = self.phone.settings.language();
        let control = Control::default();
        let cancel = control.clone();
        let origin = request.origin.clone();
        match thread::Builder::new()
            .name("local-download".into())
            .spawn(move || {
                let result = inspect_selection(&request)
                    .map_err(|notice| notice.render(language).into_owned());
                if !cancel.stopped() {
                    dialog::show(request, result, language, cancel);
                }
            }) {
            Ok(worker) => {
                self.lan_share = Some(Share {
                    control,
                    worker,
                    origin,
                })
            }
            Err(_) => self.share_notice(message!("无法打开扫码传文件窗口")),
        }
    }

    pub(in crate::gui) fn share_notice(&mut self, text: Message) {
        self.phone.settings.set_notice(Some(text.clone()));
        self.report_send(text);
    }
}

fn serve(
    mut request: Request<HistoryRowId>,
    network: Network,
    ctrl: Control,
    events: mpsc::Sender<Event>,
    lang: Language,
) -> Result<(), Message> {
    // Use the existing forced stream for one raw file or one delete-on-close
    // ZIP. Never launch a shortcut or touch the clipboard for this mode.
    request.mode = Mode::Shortcut;
    let payload = archive::prepare(&request, u64::MAX, true, || ctrl.stopped(), |_, _| Ok(()))
        .map_err(|err| err.notice())?;
    let Payload::Stream {
        file, name, size, ..
    } = payload
    else {
        return Err(PrepareError::Unsupported.notice());
    };
    let still_selected = || share_networks().iter().any(|(_, n)| *n == network);
    if !still_selected() {
        return Err(message!("网络已变化，分享已停止。请重新选择网络。"));
    }
    lan::run(
        network,
        Download { file, name, size },
        ctrl,
        events,
        lang == Language::En,
        still_selected,
    )
    .map_err(|_| message!("无法开启分享，请检查局域网连接、防火墙和 VPN。"))
}
