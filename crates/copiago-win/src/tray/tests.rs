use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::{
    Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW},
    UI::WindowsAndMessaging::{
        DispatchMessageW, GetIconInfo, HICON, ICONINFO, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
    },
};

use super::*;

const ACTION_MESSAGE: u32 = WM_APP + 19;
const LABELS: TrayMenuLabels<'static> = TrayMenuLabels {
    history: "剪贴板历史",
    use_latest: "使用 iPhone 上最新复制的内容",
    pause_15: "暂停 15 分钟",
    pause_hour: "暂停 1 小时",
    pause_manual: "暂停直到手动恢复",
    resume: "立即恢复",
    settings: "连接与设置",
    exit: "退出",
};

#[derive(Default)]
struct Shell {
    unavailable: bool,
    retained: bool,
    reject_version: bool,
    notices: Vec<Notice>,
}

struct Notice {
    message: NOTIFY_ICON_MESSAGE,
    flags: u32,
    callback: u32,
    icon_size: Option<(i32, i32)>,
    version: u32,
    tip: [u16; 128],
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
}

pub(super) fn mock_notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> Option<bool> {
    SHELL.with_borrow_mut(|shell| {
        let shell = shell.as_mut()?;
        // SAFETY: icon_data initializes the union's single u32 slot to zero, or
        // add_icon sets it to uVersion before NIM_SETVERSION.
        let version = unsafe { data.Anonymous.uVersion };
        shell.notices.push(Notice {
            message,
            flags: data.uFlags,
            callback: data.uCallbackMessage,
            icon_size: (!data.hIcon.is_null()).then(|| icon_dimensions(data.hIcon)),
            version,
            tip: data.szTip,
        });
        Some(match message {
            _ if shell.unavailable => false,
            NIM_ADD => !shell.retained,
            NIM_SETVERSION => !shell.reject_version,
            _ => true,
        })
    })
}

struct Mock;

impl Mock {
    fn install(shell: Shell) -> Self {
        SHELL.set(Some(shell));
        Self
    }

    fn change(apply: impl FnOnce(&mut Shell)) {
        SHELL.with_borrow_mut(|shell| apply(shell.as_mut().unwrap()));
    }

    fn notices() -> Vec<Notice> {
        SHELL.with_borrow_mut(|shell| std::mem::take(&mut shell.as_mut().unwrap().notices))
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        SHELL.set(None);
    }
}

struct HostWindow(HWND);

impl HostWindow {
    fn new() -> Self {
        // SAFETY: STATIC is a predefined class; the new hidden window has no parent or data.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!window.is_null());
        Self(window)
    }

    fn isolated_tray(&self) -> (Instance, Tray) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let namespace = format!("tray-{}-{now}", std::process::id());
        let instance = Instance::acquire_isolated(&namespace, false)
            .unwrap()
            .unwrap();
        let tray = Tray::new(&instance, self.0, ACTION_MESSAGE, LABELS).unwrap();
        (instance, tray)
    }

    fn action(&self) -> Option<TrayAction> {
        take_message(self.0, ACTION_MESSAGE, ACTION_MESSAGE)
            .and_then(|message| TrayAction::from_wparam(message.wParam))
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: This test thread owns the hidden receiver.
        unsafe { DestroyWindow(self.0) };
    }
}

#[test]
fn taskbar_created_restores_current_appearance_after_failed_attempts() {
    let _mock = Mock::install(Shell::default());
    let host = HostWindow::new();
    let (_instance, tray) = host.isolated_tray();
    assert_eq!(operations(Mock::notices()), [NIM_ADD, NIM_SETVERSION]);
    tray.set_icon_state(TrayIconState::Connected);
    tray.set_tooltip("CopiaGo · 已连接");
    Mock::notices();

    Mock::change(|shell| shell.unavailable = true);
    taskbar_created(&tray);
    assert_eq!(tray.state.retries.get(), 10);
    send_timer(&tray, RETRY_TIMER);
    assert_eq!(tray.state.retries.get(), 9);
    let failed = Mock::notices();
    assert_eq!(
        operations(failed),
        [NIM_ADD, NIM_MODIFY, NIM_ADD, NIM_MODIFY]
    );

    Mock::change(|shell| shell.unavailable = false);
    send_timer(&tray, RETRY_TIMER);
    assert_eq!(tray.state.retries.get(), 0);
    assert!(matches!(
        tray.state.callbacks.get(),
        Some(CallbackFormat::Version4)
    ));
    let restored = Mock::notices();
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].message, NIM_ADD);
    assert_eq!(
        restored[0].flags,
        NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP
    );
    assert_eq!(restored[0].tip, fit_utf16("CopiaGo · 已连接"));
    assert!(restored[0].icon_size.is_some());
    assert_eq!(restored[1].message, NIM_SETVERSION);
    assert_eq!(restored[1].version, NOTIFYICON_VERSION_4);
}

#[test]
fn retained_icon_recovers_clicks_when_only_modify_succeeds_on_retry() {
    let _mock = Mock::install(Shell::default());
    let host = HostWindow::new();
    let (_instance, tray) = host.isolated_tray();
    Mock::change(|shell| shell.unavailable = true);
    taskbar_created(&tray);
    Mock::notices();
    tray.set_tooltip("private tooltip");
    assert!(Mock::notices().is_empty());

    // Explorer still owns this icon, so every duplicate ADD will fail.
    Mock::change(|shell| {
        shell.unavailable = false;
        shell.retained = true;
        // Failure to renegotiate must not downgrade an existing v4 icon.
        shell.reject_version = true;
    });
    send_timer(&tray, RETRY_TIMER);
    send_select(&tray, ICON_ID, NIN_SELECT);
    assert_eq!(host.action(), Some(TrayAction::TogglePopup));
    assert_eq!(host.action(), None);
    let restored = Mock::notices();
    assert_eq!(restored.len(), 3);
    assert_eq!(
        restored[1].flags,
        NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP
    );
    assert_eq!(restored[1].tip, fit_utf16("private tooltip"));
    assert_eq!(restored[1].callback, WM_CALLBACK);
    assert_eq!(operations(restored), [NIM_ADD, NIM_MODIFY, NIM_SETVERSION]);
    send_timer(&tray, RETRY_TIMER);
    assert!(Mock::notices().is_empty());
}

#[test]
fn retained_icon_accepts_valid_clicks_during_and_after_bounded_retries() {
    let _mock = Mock::install(Shell::default());
    let host = HostWindow::new();
    let (_instance, tray) = host.isolated_tray();
    Mock::change(|shell| shell.unavailable = true);
    taskbar_created(&tray);
    send_select(&tray, ICON_ID + 1, NIN_SELECT);
    send_select(&tray, ICON_ID, WM_LBUTTONUP);
    assert_eq!(host.action(), None);
    send_select(&tray, ICON_ID, NIN_KEYSELECT);
    assert_eq!(host.action(), Some(TrayAction::OpenHistory));
    Mock::notices();
    for _ in 0..10 {
        send_timer(&tray, RETRY_TIMER);
    }
    assert_eq!(
        operations(Mock::notices()),
        [NIM_ADD, NIM_MODIFY].repeat(10)
    );
    send_timer(&tray, RETRY_TIMER);
    assert!(Mock::notices().is_empty());
    send_select(&tray, ICON_ID, NIN_SELECT);
    assert_eq!(host.action(), Some(TrayAction::TogglePopup));

    // A new icon may use a different callback protocol after Explorer restarts.
    Mock::change(|shell| {
        shell.unavailable = false;
        shell.reject_version = true;
    });
    taskbar_created(&tray);
    send_select(&tray, ICON_ID, NIN_SELECT);
    assert_eq!(host.action(), None);
    for input in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
        // SAFETY: A legacy callback uses the icon ID in wParam on this test window.
        unsafe { SendMessageW(tray.hwnd(), WM_CALLBACK, ICON_ID as WPARAM, input as LPARAM) };
    }
    assert_eq!(host.action(), Some(TrayAction::IconPress));
    assert_eq!(host.action(), Some(TrayAction::TogglePopup));
    assert_eq!(host.action(), None);
}

#[test]
fn only_one_toggle_per_mouse_selection_and_keyboard_always_opens() {
    let _mock = Mock::install(Shell::default());
    let host = HostWindow::new();
    let (_instance, tray) = host.isolated_tray();
    for down in [WM_LBUTTONDOWN, WM_LBUTTONDBLCLK] {
        send_select(&tray, ICON_ID, down);
        send_select(&tray, ICON_ID, WM_LBUTTONUP);
        send_select(&tray, ICON_ID, NIN_SELECT);
        assert_eq!(host.action(), Some(TrayAction::IconPress));
        assert_eq!(host.action(), Some(TrayAction::TogglePopup));
        assert_eq!(host.action(), None);
    }
    send_select(&tray, ICON_ID, NIN_KEYSELECT);
    assert_eq!(host.action(), Some(TrayAction::OpenHistory));
    assert_eq!(host.action(), None);
}

#[test]
fn posted_mouse_callbacks_preserve_the_shell_message_time() {
    let _mock = Mock::install(Shell::default());
    let host = HostWindow::new();
    let (_instance, tray) = host.isolated_tray();
    for input in [WM_LBUTTONDOWN, NIN_SELECT] {
        post(
            tray.hwnd(),
            WM_CALLBACK,
            0,
            ((ICON_ID << 16) | input) as LPARAM,
        );
        let callback = take_message(tray.hwnd(), WM_CALLBACK, WM_CALLBACK).unwrap();
        // SAFETY: This message was removed from the test thread's queue.
        unsafe { DispatchMessageW(&callback) };
        let action = take_message(host.0, ACTION_MESSAGE, ACTION_MESSAGE).unwrap();
        assert_eq!(action.lParam as u32, callback.time);
    }
}

fn send_select(tray: &Tray, icon: u32, input: u32) {
    // SAFETY: Only the test window receives this packed version 4 callback.
    unsafe {
        SendMessageW(
            tray.hwnd(),
            WM_CALLBACK,
            0,
            ((icon << 16) | input) as LPARAM,
        )
    };
}

fn operations(notices: Vec<Notice>) -> Vec<NOTIFY_ICON_MESSAGE> {
    notices.into_iter().map(|notice| notice.message).collect()
}

fn send_timer(tray: &Tray, timer: usize) {
    // SAFETY: The message has integral parameters and targets only this tray HWND.
    unsafe { SendMessageW(tray.hwnd(), WM_TIMER, timer, 0) };
}

fn taskbar_created(tray: &Tray) {
    // SAFETY: Simulate the registered Explorer message on this HWND only.
    unsafe { SendMessageW(tray.hwnd(), tray.state.taskbar_created, 0, 0) };
    dispatch_tray_messages(tray);
}

fn dispatch_tray_messages(tray: &Tray) {
    while let Some(message) = take_message(tray.hwnd(), 0, 0) {
        // SAFETY: The message was retrieved from this UI thread.
        unsafe { DispatchMessageW(&message) };
    }
}

fn take_message(window: HWND, minimum: u32, maximum: u32) -> Option<MSG> {
    // SAFETY: All-zero MSG is valid before PeekMessageW writes its fields.
    let mut message: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: message is writable, and the handle belongs to this thread.
    (unsafe { PeekMessageW(&mut message, window, minimum, maximum, PM_REMOVE) } != 0)
        .then_some(message)
}

fn icon_dimensions(icon: HICON) -> (i32, i32) {
    // SAFETY: ICONINFO is an output struct with zeroable fields.
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    // SAFETY: The icon is live and info is writable.
    assert_ne!(unsafe { GetIconInfo(icon, &mut info) }, 0);
    // SAFETY: BITMAP is an output struct with zeroable fields.
    let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
    // SAFETY: GetIconInfo returned caller-owned bitmaps to query and release.
    let copied = unsafe {
        let copied = GetObjectW(
            info.hbmColor,
            size_of::<BITMAP>() as i32,
            (&mut bitmap as *mut BITMAP).cast(),
        );
        DeleteObject(info.hbmColor);
        DeleteObject(info.hbmMask);
        copied
    };
    assert_ne!(copied, 0);
    (bitmap.bmWidth, bitmap.bmHeight)
}
