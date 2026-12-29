//! A dedicated native dialog owns the QR and approval. Its own message loop
//! keeps the tray responsive even while the phone is downloading.
use super::*;
use qrcodegen::{QrCode, QrCodeEcc};
use std::{cell::RefCell, ptr::null_mut, time::Duration};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{CreateBitmap, DeleteObject},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

const PRIMARY: i32 = 3;
const TITLE: i32 = 10;
const FILES: i32 = 11;
const CHOOSE: i32 = 12;
const ADAPTER: i32 = 13;
const QR: i32 = 14;
const INFO: i32 = 15;

struct Dialog {
    language: Language,
    cancel: Control,
    request: Option<Request<HistoryRowId>>,
    selection: Result<u64, String>,
    networks: Vec<(String, Network)>,
    events: Option<mpsc::Receiver<Event>>,
    worker: Option<thread::JoinHandle<Result<(), Message>>>,
    approve_after: Option<Instant>,
    finished: bool,
}

pub(super) fn show(
    request: Request<HistoryRowId>,
    selection: Result<u64, String>,
    language: Language,
    cancel: Control,
) {
    let state = RefCell::new(Dialog {
        language,
        cancel: cancel.clone(),
        request: Some(request),
        selection,
        networks: share_networks(),
        events: None,
        worker: None,
        approve_after: None,
        finished: false,
    });
    // SAFETY: Resource 401 is linked into this executable. DialogBox runs
    // synchronously on this thread and the RefCell outlives all callbacks.
    let result = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(std::ptr::null()),
            401usize as _,
            null_mut(),
            Some(dispatch),
            std::ptr::from_ref(&state) as isize,
        )
    };
    cancel.cancel();
    if result == -1 {
        let text = wide(&tr!(language, "无法打开扫码传文件窗口"));
        // SAFETY: Both strings are NUL-terminated and valid for this call.
        unsafe {
            MessageBoxW(
                null_mut(),
                text.as_ptr(),
                windows_sys::w!("CopiaGo"),
                MB_ICONERROR,
            );
        }
    }
}

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: l is the RefCell passed by show for this synchronous dialog.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, l);
        }
    }
    // SAFETY: Only WM_INITDIALOG sets this slot and show outlives the dialog.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Dialog>;
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: This thread owns the cell. Updating child controls can reenter us.
    let Ok(mut state) = (unsafe { &*ptr }).try_borrow_mut() else {
        return 0;
    };
    let view = View(hwnd);
    match msg {
        WM_INITDIALOG => state.init(view),
        WM_COMMAND if w == PRIMARY as usize => state.action(view),
        WM_TIMER => state.tick(view),
        WM_CLOSE | WM_COMMAND if msg == WM_CLOSE || w == IDCANCEL as usize => {
            state.cancel.cancel();
            view.clear_qr();
            // SAFETY: This is the live modal dialog owned by the current thread.
            unsafe {
                EndDialog(hwnd, 1);
            }
        }
        _ => return 0,
    }
    1
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Copy, Clone)]
struct View(HWND);

impl View {
    fn text(self, id: i32, text: &str) {
        // SAFETY: Windows copies the temporary UTF-16 string synchronously.
        unsafe {
            SetDlgItemTextW(self.0, id, wide(text).as_ptr());
        }
    }
    fn visible(self, id: i32, show: bool) {
        // SAFETY: The dialog and controls are live on this thread.
        unsafe {
            ShowWindow(
                GetDlgItem(self.0, id),
                if show { SW_SHOWNA } else { SW_HIDE },
            );
        }
    }
    fn add(self, id: i32, kind: u32, text: &str) -> isize {
        // SAFETY: The string is copied during this synchronous LB/CB_ADDSTRING.
        unsafe { SendDlgItemMessageW(self.0, id, kind, 0, wide(text).as_ptr() as isize) }
    }
    fn clear_qr(self) {
        self.visible(QR, false);
        // SAFETY: STM_SETIMAGE detaches our bitmap and returns it to the caller.
        unsafe {
            let old = SendDlgItemMessageW(self.0, QR, STM_SETIMAGE, IMAGE_BITMAP as usize, 0);
            if old != 0 {
                DeleteObject(old as _);
            }
        }
    }
    fn qr(self, url: &str) -> bool {
        let Ok(qr) = QrCode::encode_text(url, QrCodeEcc::Medium) else {
            return false;
        };
        let mut rect = RECT {
            left: 0,
            right: 0,
            top: 0,
            bottom: 0,
        };
        // SAFETY: The dialog owns the live static control and rect is writable.
        unsafe {
            GetClientRect(GetDlgItem(self.0, QR), &mut rect);
        }
        let scale = rect.right.min(rect.bottom).min(1024) / (qr.size() + 8);
        if scale < 1 {
            return false;
        }
        let side = (qr.size() + 8) * scale;
        let pixels: Vec<u32> = (0..side * side)
            .map(|i| {
                if qr.get_module(i % side / scale - 4, i / side / scale - 4) {
                    0
                } else {
                    0x00ffffff
                }
            })
            .collect();
        // SAFETY: The 32-bit bitmap has side² initialized pixels. The static
        // control borrows the bitmap until clear_qr detaches and deletes it.
        unsafe {
            let bitmap = CreateBitmap(side, side, 1, 32, pixels.as_ptr().cast());
            if bitmap.is_null() {
                return false;
            }
            SendDlgItemMessageW(
                self.0,
                QR,
                STM_SETIMAGE,
                IMAGE_BITMAP as usize,
                bitmap as isize,
            );
            if SendDlgItemMessageW(self.0, QR, STM_GETIMAGE, IMAGE_BITMAP as usize, 0) == 0 {
                DeleteObject(bitmap);
                return false;
            }
        }
        self.visible(QR, true);
        true
    }
}

impl Dialog {
    fn init(&mut self, view: View) {
        let lang = self.language;
        // SAFETY: A live modal window is given a NUL-terminated caption and a
        // timer without a callback. Windows removes it on window destruction.
        unsafe {
            SetWindowTextW(view.0, wide(&tr!(lang, "CopiaGo · 扫码传文件")).as_ptr());
            if SetTimer(view.0, 1, 180, None) == 0 {
                self.finish(view, &tr!(lang, "无法打开扫码传文件窗口"));
                return;
            }
        }
        view.visible(QR, false);
        view.text(IDCANCEL, &tr!(lang, "取消"));
        let Ok(size) = &self.selection else {
            let error = self.selection.as_ref().unwrap_err().clone();
            self.finish(view, &error);
            return;
        };
        let paths = &self.request.as_ref().unwrap().paths;
        view.text(
            TITLE,
            &tr!(
                lang,
                "{count} 个文件 · {size} · 5 分钟内扫码并确认",
                count = paths.len(),
                size = human_size(*size)
            ),
        );
        for path in paths.iter() {
            if view.add(FILES, LB_ADDSTRING, &path.to_string_lossy()) < 0 {
                self.finish(view, &tr!(lang, "无法显示完整选区，请重新选择文件"));
                return;
            }
        }
        view.text(CHOOSE, &tr!(lang, "仅在此网络提供下载"));
        if self.networks.is_empty() {
            self.finish(
                view,
                &tr!(
                    lang,
                    "没有可用的局域网地址。请连接可信 Wi-Fi 或有线网络，检查 VPN 和网络隔离。"
                ),
            );
            return;
        }
        for (i, (name, _)) in self.networks.iter().enumerate() {
            if view.add(ADAPTER, CB_ADDSTRING, name) != i as isize {
                self.finish(view, &tr!(lang, "无法显示网络，请重新选择文件"));
                return;
            }
        }
        // SAFETY: Both are integer-only messages to initialized controls.
        unsafe {
            SendDlgItemMessageW(view.0, ADAPTER, CB_SETCURSEL, 0, 0);
            SendDlgItemMessageW(view.0, FILES, LB_SETHORIZONTALEXTENT, 4096, 0);
        }
        view.text(INFO,&tr!(lang,"仅限可信网络。HTTP 未加密，可能被窃听或篡改。请勿发送敏感文件。多份文件将打包为 ZIP。"));
        view.text(PRIMARY, &tr!(lang, "确认并生成二维码"));
    }

    fn action(&mut self, view: View) {
        if self.finished || self.cancel.stopped() {
            return;
        }
        let lang = self.language;
        if let Some(after) = self.approve_after {
            if Instant::now() >= after {
                self.approve_after = None;
                self.cancel.approve();
                view.visible(PRIMARY, false);
                view.text(TITLE, &tr!(lang, "已允许本次访问"));
                view.text(
                    INFO,
                    &tr!(
                        lang,
                        "请在 Safari 点「下载文件」。确认后最多开放 1 小时，可随时停止。"
                    ),
                );
            }
            return;
        }
        // SAFETY: Read the selected item index, with no caller-owned output buffer.
        let index = unsafe { SendDlgItemMessageW(view.0, ADAPTER, CB_GETCURSEL, 0, 0) };
        let Some((_, network)) = self.networks.get(index as usize).cloned() else {
            return;
        };
        let Some(request) = self.request.take() else {
            return;
        };
        for id in [CHOOSE, ADAPTER, PRIMARY] {
            view.visible(id, false);
        }
        view.text(TITLE, &tr!(lang, "正在核对文件并准备下载…"));
        view.text(IDCANCEL, &tr!(lang, "停止分享"));
        let (tx, rx) = mpsc::channel();
        let control = self.cancel.clone();
        match thread::Builder::new()
            .name("local-http".into())
            .spawn(move || serve(request, network, control, tx, lang))
        {
            Ok(worker) => {
                self.worker = Some(worker);
                self.events = Some(rx);
            }
            Err(_) => self.finish(
                view,
                &tr!(lang, "无法开启分享，请检查局域网连接、防火墙和 VPN。"),
            ),
        }
    }

    fn finish(&mut self, view: View, notice: &str) {
        self.finished = true;
        self.cancel.cancel();
        view.clear_qr();
        view.visible(FILES, self.selection.is_ok());
        for id in [PRIMARY, CHOOSE, ADAPTER] {
            view.visible(id, false);
        }
        view.text(TITLE, &tr!(self.language, "分享已关闭"));
        view.text(INFO, notice);
        view.text(IDCANCEL, &tr!(self.language, "关闭"));
    }

    fn tick(&mut self, view: View) {
        if self.finished {
            return;
        }
        let lang = self.language;
        if self.cancel.stopped() {
            self.finish(
                view,
                &tr!(lang, "分享已停止。请检查文件来源和网络后重新发起。"),
            );
            return;
        }
        while let Some(event) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match event {
                Event::Ready(url) => {
                    view.visible(FILES, false);
                    if !view.qr(&url) {
                        self.finish(view, &tr!(lang, "无法显示二维码，分享已停止"));
                        return;
                    }
                    view.text(TITLE, &tr!(lang, "用 iPhone 相机扫码，点「请求下载」"));
                    view.text(INFO,&tr!(lang,"5 分钟内完成确认。无法打开时，请确认两端在同一网络，检查访客网络隔离、防火墙和 VPN。"));
                }
                Event::Confirm(ip, code) => {
                    view.clear_qr();
                    view.visible(FILES, true);
                    view.text(
                        TITLE,
                        &tr!(lang, "核对号码  {code}  ·  {ip}", code = code, ip = ip),
                    );
                    view.text(INFO,&tr!(lang,"请核对手机显示的 6 位数字。仅在号码一致且确实由你发起时允许，否则请停止分享。"));
                    self.approve_after = Some(Instant::now() + Duration::from_millis(650));
                    view.text(PRIMARY, &tr!(lang, "号码一致，允许下载"));
                    view.visible(PRIMARY, true);
                }
                Event::Sending => view.text(TITLE, &tr!(lang, "正在向 Safari 发送文件…")),
                Event::Waiting => {
                    view.text(TITLE, &tr!(lang, "尚未发完，等待 Safari 继续下载"));
                    view.text(
                        INFO,
                        &tr!(
                            lang,
                            "可在原页面重试。请先检查 Safari 下载列表，避免重复下载。"
                        ),
                    );
                }
                Event::Sent => {
                    view.text(TITLE, &tr!(lang, "数据已发送，保存未确认"));
                    view.text(
                        INFO,
                        &tr!(
                            lang,
                            "请在 iPhone「文件」App 的 Safari 下载位置核对。15 秒后关闭分享。"
                        ),
                    );
                }
                Event::Expired => {
                    self.finish(view, &tr!(lang, "已超时，原二维码失效。请重新发起分享。"));
                    return;
                }
                Event::Closed => {
                    self.finish(view, &tr!(lang, "请打开 iPhone「文件」App，点「浏览」，在「下载」或 Safari 设置的下载位置核对文件。"));
                    return;
                }
            }
        }
        if self.worker.as_ref().is_some_and(|h| h.is_finished()) {
            let result = self.worker.take().unwrap().join();
            if !matches!(result, Ok(Ok(()))) {
                let notice = match result {
                    Ok(Err(message)) => message.render(lang),
                    _ => tr!(lang, "无法开启分享，请检查局域网连接、防火墙和 VPN。"),
                };
                self.finish(view, &notice);
            }
        }
    }
}
