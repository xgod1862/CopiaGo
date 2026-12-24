#[cfg(windows)]
use crate::{components::xy, composition::PopupScene};
use copiago_core::shortcut::ShortcutId;
use qrcodegen::{QrCode, QrCodeEcc};
#[cfg(windows)]
use windows::{UI::Composition::ContainerVisual, core::Result};
#[cfg(windows)]
use windows_numerics::Vector2;

/// Shared by the settings and history QR panels. Each item is a single visible line.
#[cfg(windows)]
pub(crate) const ADD_STEPS: [&str; 3] = [
    "用 iPhone 自带的「相机」扫码",
    "点链接添加「CopiaGo传文件」",
    "保留指令原名，回电脑点「已添加」",
];

#[cfg(windows)]
pub(crate) fn draw_qr(
    scene: &PopupScene,
    parent: &ContainerVisual,
    id: ShortcutId,
    x: f32,
    y: f32,
) -> Result<()> {
    let (side, pixels) = qr_pixels(id);
    let qr = scene.thumbnail(side, side, &pixels, Vector2::new(120., 120.))?;
    qr.SetOffset(xy(x, y))?;
    parent.Children()?.InsertAtTop(&qr)
}

fn qr_pixels(id: ShortcutId) -> (u32, Vec<u8>) {
    // Public iCloud link only, no device or transfer identifiers.
    let qr = QrCode::encode_text(&id.share_url(), QrCodeEcc::Medium)
        .expect("fixed-length shortcut URL fits QR");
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

#[cfg(test)]
pub(crate) fn test_id() -> ShortcutId {
    let bytes = br#"{"version":"1.1.0","minimumVersion":"1.0.0","shortcutId":"0123456789abcdef0123456789abcdef","changelog":"test"}"#;
    copiago_core::shortcut::ShortcutConfig::parse(bytes.to_vec())
        .unwrap()
        .id()
}

#[test]
fn different_share_ids_produce_different_qr_images() {
    let (side, pixels) = qr_pixels(test_id());
    assert_ne!(pixels, qr_pixels(ShortcutId::BUILTIN).1);
    let expected = QrCode::encode_text(
        "https://www.icloud.com/shortcuts/0123456789abcdef0123456789abcdef",
        QrCodeEcc::Medium,
    )
    .unwrap();
    assert_eq!(side as i32, (expected.size() + 8) * 4);
    for y in 0..expected.size() {
        for x in 0..expected.size() {
            let index = ((y + 4) * side as i32 + x + 4) as usize * 16;
            assert_eq!(pixels[index] == 0, expected.get_module(x, y));
        }
    }
}
