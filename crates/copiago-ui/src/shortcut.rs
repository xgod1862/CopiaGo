use crate::{components::xy, composition::PopupScene};
use qrcodegen::{QrCode, QrCodeEcc};
use windows::{UI::Composition::ContainerVisual, core::Result};
use windows_numerics::Vector2;

// Verified on iPhone. Both QR surfaces and their confirmation actions must
// use the same protocol. See docs/qa/unified-shortcut.md before replacing it.
pub(crate) const UNIFIED_SHARE_URL: Option<&str> =
    Some("https://www.icloud.com/shortcuts/774e8d2061d14a9197c4d320588b9b17");
const LEGACY_URL: &str = "https://www.icloud.com/shortcuts/aaa4348b3ce648c88b07a9564a03c124";
/// Shared by the settings and history QR panels. Each item is a single visible line.
pub(crate) const ADD_STEPS: [&str; 3] = [
    if UNIFIED_SHARE_URL.is_some() {
        "用 iPhone 自带的「相机」扫码"
    } else {
        "扫码添加旧版快捷指令"
    },
    "点链接添加「CopiaGo传文件」",
    "保留指令原名，回电脑点「已添加」",
];
pub(crate) fn draw_qr(scene: &PopupScene, parent: &ContainerVisual, x: f32, y: f32) -> Result<()> {
    let (side, pixels) = qr_pixels();
    let qr = scene.thumbnail(side, side, &pixels, Vector2::new(120., 120.))?;
    qr.SetOffset(xy(x, y))?;
    parent.Children()?.InsertAtTop(&qr)
}

fn qr_pixels() -> (u32, Vec<u8>) {
    // Fixed public iCloud link, no device or transfer identifiers.
    let qr = QrCode::encode_text(UNIFIED_SHARE_URL.unwrap_or(LEGACY_URL), QrCodeEcc::Medium)
        .expect("fixed shortcut URL fits QR");
    let side = (qr.size() + 8) as u32 * 4;
    let mut bgra = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let c = if qr.get_module((x / 4) as i32 - 4, (y / 4) as i32 - 4) {
                0
            } else {
                255
            };
            bgra.extend_from_slice(&[c, c, c, 255]);
        }
    }
    (side, bgra)
}
