use std::ffi::OsString;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStringExt;
use std::time::Instant;

use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};

use super::*;

#[test]
fn diagnostic_errors_drop_untrusted_text_but_keep_codec_and_os_codes() {
    let error = ClipboardError::Win32(std::io::Error::other("secret filename"));
    assert_eq!(error.diagnostic_fields(), "error=win32 os_code=None");
    let error = ClipboardError::Win32(std::io::Error::from_raw_os_error(5));
    assert_eq!(error.diagnostic_fields(), "error=win32 os_code=Some(5)");
    let error = ClipboardError::ImageCodec(0xc00d5212u32 as i32);
    assert_eq!(
        error.diagnostic_fields(),
        "error=codec code=0xc00d5212 missing_codec=true"
    );
}

const TEXT: &str = "剪贴板\r\nCopiaGo 📋";
const PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\
    \x00\x02\x00\x00\x00\x02\x08\x06\x00\x00\x00\x72\xb6\x0d\x24\x00\x00\x00\
    \x1d\x49\x44\x41\x54\x78\x01\x01\x12\x00\xed\xff\x00\x00\x00\x00\x00\x5b\
    \x59\x51\x80\x00\x00\x11\xff\xff\x15\x8f\x00\x4b\x1f\x10\x04\x84\x87\x36\
    \x5a\xc9\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
const DIB_V5_HEADER_BYTES: usize = 124;
const PIXELS: &[u8] = &[0, 0, 0, 0, 81, 89, 91, 128, 255, 17, 0, 255, 0, 143, 21, 75];

#[test]
fn jpeg_and_heic_prepare_with_and_without_a_system_decoder() {
    for (format, input) in [
        (
            "jpeg",
            include_bytes!("../image/fixtures/two-colors.jpg").as_slice(),
        ),
        (
            "heic",
            include_bytes!("../image/fixtures/two-colors.heic").as_slice(),
        ),
    ] {
        let started = Instant::now();
        let result = prepare_image_write(input);
        let prepare_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let (mut dib, mut png) = result.unwrap();
        println!(
            "input={format} bytes={} prepare_ms={prepare_ms:.2}",
            input.len()
        );

        let decoded = png
            .with_bytes(|bytes| image::decode(bytes))
            .unwrap()
            .unwrap();
        assert_eq!(decoded.dimensions(), (160, 96));
        let red = &decoded.pixels()[40 * 4..41 * 4];
        let green = &decoded.pixels()[120 * 4..121 * 4];
        assert!(red[2] > 180 && red[1] < 80 && red[3] == 255);
        assert!(green[1] > 160 && green[2] < 80 && green[3] == 255);
        dib.with_bytes(|bytes| {
            assert!(bytes[4..8] == 160u32.to_le_bytes());
            assert!(bytes[8..12] == (-96i32).to_le_bytes());
            assert_eq!(&bytes[DIB_V5_HEADER_BYTES..], decoded.pixels());
        })
        .unwrap();

        let scaled = image::decode_scaled(input, 96, 96).unwrap();
        assert_eq!(scaled.dimensions(), (96, 58));
    }

    // Force the offline path even on CI hosts with both Windows codecs.
    let bytes = include_bytes!("../image/fixtures/transpose.heic");
    let missing = || Err(ClipboardError::ImageCodec(0xc00d5212_u32 as i32));
    let (mut dib, mut png) = finish_image_write(bytes, missing()).unwrap();
    assert!(matches!(
        finish_image_write(PNG, missing()),
        Err(ClipboardError::ImageCodec(_))
    ));
    assert!(matches!(
        finish_image_write(bytes, Err(ClipboardError::ImageTooLarge)),
        Err(ClipboardError::ImageTooLarge)
    ));
    assert!(matches!(
        finish_image_write(bytes, Err(ClipboardError::ImageCodec(-1))),
        Err(ClipboardError::ImageCodec(-1))
    ));
    assert!(matches!(
        finish_image_write(&bytes[..100], missing()),
        Err(ClipboardError::InvalidImage)
    ));
    let pixels = png
        .with_bytes(|bytes| image::decode(bytes))
        .unwrap()
        .unwrap();
    assert_eq!(pixels.dimensions(), (64, 96));
    dib.with_bytes(|bytes| assert_eq!(&bytes[DIB_V5_HEADER_BYTES..], pixels.pixels()))
        .unwrap();

    let memory = image::tests::memory_peaks();
    println!(
        "peak_working_set_bytes={} peak_private_commit_bytes={}",
        memory.PeakWorkingSetSize, memory.PeakPagefileUsage
    );
}

#[test]
fn png_for_device_preserves_exif_orientation_and_empty_hglobal_reads_cleanly() {
    let tiff = tiff_with_orientation(5);
    let converted = image::png_for_device(tiff).unwrap();
    assert_png_pixels(&converted, &[3, 2, 1, 255, 6, 5, 4, 255]);

    let memory = OwnedMemory::from_bytes(&[]).unwrap();
    // SAFETY: `memory` owns a live 0-byte HGLOBAL handle for the duration of the lock.
    let locked = unsafe { LockedMemory::new(memory.handle()) }.unwrap();
    assert!(locked.bytes().is_empty());
}

#[test]
fn exif_preview_and_zoom_use_the_same_coordinates_as_the_device() {
    let tiff = tiff_with_orientation(5);
    let sent = image::decode(&image::png_for_device(tiff.clone()).unwrap()).unwrap();
    assert_eq!(sent.dimensions(), (1, 2));
    let thumbnail = image::decode_scaled(&tiff, 1, 2).unwrap();
    let (preview, original) = image::preview_frame(&tiff, 10, 10).unwrap();
    assert_eq!(original, [1, 2]);
    for image in [thumbnail, preview] {
        assert_eq!(image.dimensions(), sent.dimensions());
        assert_eq!(image.pixels(), sent.pixels());
    }
    let bottom = image::preview_region(&tiff, [0, 1, 1, 1], 10).unwrap();
    assert_eq!(bottom.pixels(), &sent.pixels()[4..]);
    assert!(image::preview_region(&tiff, [1, 0, 1, 1], 10).is_err());
}

#[test]
fn rotated_jpeg_fits_the_display_box_before_zooming() {
    // Add a minimal APP1 EXIF IFD with orientation 6 (90 degrees clockwise).
    let source = include_bytes!("../image/fixtures/two-colors.jpg");
    let mut jpeg = source[..2].to_vec();
    jpeg.extend_from_slice(b"\xff\xe1\0\x22Exif\0\0II*\0\x08\0\0\0");
    jpeg.extend_from_slice(b"\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    jpeg.extend_from_slice(&source[2..]);
    let thumbnail = image::decode_scaled(&jpeg, 48, 100).unwrap();
    let (preview, original) = image::preview_frame(&jpeg, 48, 100).unwrap();
    assert_eq!(original, [96, 160]);
    for image in [thumbnail, preview] {
        assert_eq!(image.dimensions(), (48, 80));
        assert!(image.pixels()[2] > 180);
    }
    let bottom = image::preview_region(&jpeg, [16, 96, 64, 32], 32).unwrap();
    assert_eq!(bottom.dimensions(), (32, 16));
    assert!(bottom.pixels()[1] > 160);
}

// Two opaque RGB pixels in one row. Orientation 5 transposes the row to a column.
fn tiff_with_orientation(orientation: u32) -> Vec<u8> {
    const TAG_COUNT: u16 = 11;
    const BITS_OFFSET: u32 = 8 + 2 + 12 * TAG_COUNT as u32 + 4;
    const PIXEL_OFFSET: u32 = BITS_OFFSET + 6;
    let tags: [(u16, u16, u32, u32); TAG_COUNT as usize] = [
        (256, 4, 1, 2),            // ImageWidth
        (257, 4, 1, 1),            // ImageLength
        (258, 3, 3, BITS_OFFSET),  // BitsPerSample
        (259, 3, 1, 1),            // Compression
        (262, 3, 1, 2),            // PhotometricInterpretation: RGB
        (273, 4, 1, PIXEL_OFFSET), // StripOffsets
        (274, 3, 1, orientation),
        (277, 3, 1, 3), // SamplesPerPixel
        (278, 4, 1, 1), // RowsPerStrip
        (279, 4, 1, 6), // StripByteCounts
        (284, 3, 1, 1), // PlanarConfiguration
    ];
    let mut data = b"II*\0\x08\0\0\0".to_vec();
    data.extend_from_slice(&TAG_COUNT.to_le_bytes());
    for (tag, kind, count, value) in tags {
        data.extend_from_slice(&tag.to_le_bytes());
        data.extend_from_slice(&kind.to_le_bytes());
        data.extend_from_slice(&count.to_le_bytes());
        data.extend_from_slice(&value.to_le_bytes());
    }
    data.extend_from_slice(&[0; 4]); // next IFD
    data.extend_from_slice(&[8, 0, 8, 0, 8, 0]);
    data.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
    data
}

#[test]
fn stale_copy_is_not_success_and_changed_original_cannot_replace_a_snapshot() {
    use copiago_core::files::local::LocalFile;
    assert!(
        matches!(require_published(false), Err(ClipboardError::Win32(e)) if e.kind() == io::ErrorKind::Interrupted)
    );
    let path = std::env::temp_dir().join(format!(
        "CopiaGo-test-{:?}.png",
        windows::core::GUID::new().unwrap()
    ));
    std::fs::write(&path, PNG).unwrap();
    let local = LocalFile::capture(&path).unwrap();
    assert!(PreparedFiles::from_local(local.clone(), Some(PNG)).is_some());
    assert!(
        PreparedFiles::new(vec![path.clone(), path.clone()])
            .image
            .is_none()
    );
    std::fs::write(&path, b"changed").unwrap();
    assert!(PreparedFiles::from_local(local, Some(PNG)).is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "replaces the Windows clipboard on the test session"]
fn native_clipboard_round_trip() {
    let window = MessageWindow::new().unwrap();
    let external = MessageWindow::new().unwrap();
    let clipboard = Clipboard::new(window.0).expect("register native Windows clipboard listener");

    let before = clipboard.sequence_number();
    clipboard
        .write_text(TEXT)
        .expect("write native CF_UNICODETEXT");
    assert_ne!(before, clipboard.sequence_number());
    window.wait_for_update();
    assert!(matches!(
        clipboard.read(),
        Ok(ClipboardCopy {
            content: ClipboardRead::Own,
            ..
        })
    ));
    OpenClipboardGuard::run(external.0, |open| {
        assert!(open.available(clipboard.formats.excluded));
        for flag in [clipboard.formats.history, clipboard.formats.cloud] {
            open.with_data(flag, |data| {
                assert!(data.starts_with(&[0; 4]));
                Ok(())
            })?;
        }
        open.with_data(CF_UNICODETEXT.into(), |data| {
            assert!(matches!(read_text(data), Ok(ReadData::Text(text)) if text == TEXT));
            Ok(())
        })
    })
    .expect("read written text and privacy markers from native clipboard");

    delayed_rendering(&clipboard, &external);
    let image_started = clipboard.sequence_number();
    replace(
        external.0,
        [(
            CF_UNICODETEXT.into(),
            OwnedMemory::from_bytes(&encode_text(TEXT).unwrap()).unwrap(),
        )],
    );
    assert_ne!(clipboard.sequence_number(), image_started);
    assert!(matches!(
        clipboard.write_text_if_current("history", image_started),
        Err(ClipboardError::Win32(e)) if e.kind() == io::ErrorKind::Interrupted
    ));
    // A slow phone image must not clobber a newer user copy.
    let staged = thread::spawn(|| PreparedImage::new(PNG))
        .join()
        .unwrap()
        .unwrap();
    let discarded = staged.file.as_ref().unwrap().0.path.clone();
    assert!(!clipboard.publish_image(staged, image_started).unwrap());
    assert!(!discarded.exists());
    assert!(
        matches!(clipboard.read().map(|copy| copy.content), Ok(ClipboardRead::Text(text)) if text == TEXT)
    );

    let conversion = Instant::now();
    let current = clipboard.sequence_number();
    let staged = thread::spawn(|| PreparedImage::new(PNG))
        .join()
        .unwrap()
        .unwrap();
    assert!(
        clipboard
            .publish_image(staged, current)
            .expect("write native DIBV5 and PNG")
    );
    let write_png = conversion.elapsed();
    assert!(matches!(
        clipboard.read(),
        Ok(ClipboardCopy {
            content: ClipboardRead::Own,
            ..
        })
    ));
    clipboard.clipboard_changed();
    let paths = OpenClipboardGuard::run(external.0, |open| {
        assert!(open.available(clipboard.formats.excluded));
        assert!(open.available(clipboard.formats.drop_effect));
        open.file_list()
    })
    .unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].extension().unwrap(), "png");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), PNG);
    let dib = OpenClipboardGuard::run(external.0, |open| {
        open.with_data(clipboard.formats.png, |data| {
            assert!(image::png_payload(data)? == PNG);
            Ok(())
        })?;
        assert_eq!(open.bitmap_format()?, Some(CF_DIBV5.into()));
        assert!(open.available(CF_DIB.into())); // synthesized for legacy consumers
        open.with_data(CF_DIBV5.into(), |data| {
            assert_dib_pixels(data);
            Ok(OwnedMemory::from_bytes(data)?)
        })
    })
    .expect("read written PNG and DIBV5 from native clipboard");

    replace(external.0, [(CF_DIBV5.into(), dib)]);
    clipboard.clipboard_changed();
    assert!(!paths[0].exists());
    let reader = clipboard.image_reader().expect("DIB-only clipboard");
    let sequence = ReadSequence::new(clipboard.sequence_number());
    let worker = sequence.clone();
    let ClipboardRead::Png(png) = thread::spawn(move || reader.read_if_current(&worker))
        .join()
        .unwrap()
        .expect("read native DIBV5-only bitmap")
        .content
    else {
        panic!("DIBV5 clipboard did not return PNG");
    };
    assert!(sequence.matches(clipboard.sequence_number()));
    assert_png_pixels(&png, PIXELS);

    // Simulate a failed optional file allocation. Both image formats survive.
    let mut staged = PreparedImage::new(PNG).unwrap();
    staged.file = None;
    assert!(
        clipboard
            .publish_image(staged, clipboard.sequence_number())
            .unwrap()
    );
    OpenClipboardGuard::run(external.0, |open| {
        assert!(open.available(CF_DIBV5.into()) && open.available(clipboard.formats.png));
        assert!(!open.available(CF_HDROP.into()));
        Ok(())
    })
    .unwrap();

    replace(
        external.0,
        [(CF_DIB.into(), OwnedMemory::from_bytes(&dib24()).unwrap())],
    );
    let ClipboardRead::Png(png) = clipboard
        .read()
        .expect("read native DIB-only bitmap")
        .content
    else {
        panic!("DIB clipboard did not return PNG");
    };
    assert_png_pixels(&png, &[9, 8, 7, 255, 6, 5, 4, 255]);

    // An external PNG must win even if there is a DIB and text.
    replace(
        external.0,
        [
            (
                CF_UNICODETEXT.into(),
                OwnedMemory::from_bytes(&encode_text(TEXT).unwrap()).unwrap(),
            ),
            (CF_DIB.into(), OwnedMemory::from_bytes(&dib24()).unwrap()),
            (clipboard.formats.png, OwnedMemory::from_bytes(PNG).unwrap()),
        ],
    );
    assert!(
        matches!(clipboard.read().map(|copy| copy.content), Ok(ClipboardRead::Png(png)) if png == PNG)
    );

    // Real CF_HDROP with the Shell's Preferred DropEffect. Only a pure
    // image COPY can enter the explicit image-sync path.
    for (second, effect, expected) in [
        ("two.JPG", 1u32, true),
        ("two.jpg", 5, true),
        ("two.jpg", 2, false),
        ("note.pdf", 1, false),
    ] {
        let paths = [
            PathBuf::from(r"C:\one.png"),
            PathBuf::from(format!(r"C:\{second}")),
        ];
        replace(
            external.0,
            [
                (
                    CF_HDROP.into(),
                    OwnedMemory::from_bytes(&encode_file_list(&paths).unwrap()).unwrap(),
                ),
                (
                    clipboard.formats.drop_effect,
                    OwnedMemory::from_bytes(&effect.to_le_bytes()).unwrap(),
                ),
            ],
        );
        match clipboard.read().unwrap().content {
            ClipboardRead::ImageFiles(found) if expected => assert_eq!(found, paths),
            ClipboardRead::Files(found) if !expected => assert_eq!(found, paths),
            _ => panic!("wrong Shell selection classification"),
        }
    }
    let image = copiago_core::clip::ImageItem {
        bytes: PNG.to_vec(),
        uti: "public.png".into(),
    };
    let images = vec![image; 3];
    let group = PreparedImages::new(&images).unwrap();
    let group_paths = group.0.paths();
    assert_eq!(group_paths.len(), 3);
    assert!(group_paths.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(
        clipboard
            .publish_images(group, clipboard.sequence_number())
            .unwrap()
    );
    assert!(matches!(
        clipboard.read().unwrap().content,
        ClipboardRead::Own
    ));
    OpenClipboardGuard::run(external.0, |open| {
        assert_eq!(open.file_list()?, group_paths);
        assert!(!open.available(CF_DIBV5.into()));
        for path in &group_paths {
            assert_eq!(std::fs::read(path)?, PNG);
        }
        Ok(())
    })
    .unwrap();
    let stale = clipboard.sequence_number();
    let pending = PreparedImages::new(&images).unwrap();
    let pending_paths = pending.0.paths();
    clipboard.write_text(TEXT).unwrap();
    assert!(!clipboard.publish_images(pending, stale).unwrap());
    assert!(
        group_paths
            .iter()
            .chain(&pending_paths)
            .all(|path| !path.exists())
    );

    let paths = test_paths();
    replace(
        external.0,
        [(
            CF_HDROP.into(),
            OwnedMemory::from_bytes(&encode_file_list(&paths).unwrap()).unwrap(),
        )],
    );
    assert!(
        matches!(clipboard.read().unwrap().content,ClipboardRead::Files(found) if found==paths)
    );
    replace(
        external.0,
        [
            (
                CF_HDROP.into(),
                OwnedMemory::from_bytes(&encode_file_list(&paths).unwrap()).unwrap(),
            ),
            (
                clipboard.formats.excluded,
                OwnedMemory::from_bytes(&[1, 0, 0, 0]).unwrap(),
            ),
        ],
    );
    assert!(matches!(
        clipboard.read().unwrap().content,
        ClipboardRead::Empty
    ));
    clipboard
        .write_files(&paths)
        .expect("write native CF_HDROP");
    assert!(matches!(
        clipboard.read(),
        Ok(ClipboardCopy {
            content: ClipboardRead::Own,
            ..
        })
    ));
    OpenClipboardGuard::run(external.0, |open| {
        let handle = retry(|| {
            // SAFETY: The clipboard is open and CF_HDROP must belong to it.
            let data = unsafe { GetClipboardData(CF_HDROP.into()) };
            if data.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(data)
            }
        })?;
        // SAFETY: The live CF_HDROP handle stays owned by the open clipboard.
        let count = unsafe { DragQueryFileW(handle, u32::MAX, null_mut(), 0) };
        assert_eq!(count as usize, paths.len());
        for (index, expected) in paths.iter().enumerate() {
            // SAFETY: A null buffer asks for the required length.
            let length = unsafe { DragQueryFileW(handle, index as u32, null_mut(), 0) };
            let mut buffer = vec![0u16; length as usize + 1];
            // SAFETY: The writable buffer has room for length plus the terminator.
            let copied =
                unsafe { DragQueryFileW(handle, index as u32, buffer.as_mut_ptr(), length + 1) };
            assert_eq!(copied, length);
            let path = OsString::from_wide(&buffer[..length as usize]);
            assert!(expected.as_os_str() == path);
        }
        open.with_data(clipboard.formats.drop_effect, |data| {
            assert!(data.starts_with(&DROPEFFECT_COPY.to_le_bytes()));
            Ok(())
        })
    })
    .expect("verify native file list using the Shell drop-list API");

    let before = clipboard.sequence_number();
    assert!(matches!(
        clipboard.write_image(&oversized_png()),
        Err(ClipboardError::ImageTooLarge)
    ));
    assert_eq!(before, clipboard.sequence_number());

    replace(
        external.0,
        [(
            clipboard.formats.png,
            OwnedMemory::from_bytes(&oversized_png()).unwrap(),
        )],
    );
    assert!(matches!(
        clipboard.read(),
        Err(ClipboardError::ImageTooLarge)
    ));
    replace(
        external.0,
        [
            (
                clipboard.formats.viewer_ignore,
                OwnedMemory::from_bytes(b"1").unwrap(),
            ),
            (clipboard.formats.png, OwnedMemory::from_bytes(PNG).unwrap()),
        ],
    );
    // A password manager's marker no longer hides the copy; the caller decides.
    assert!(matches!(
        clipboard.read(),
        Ok(ClipboardCopy {
            content: ClipboardRead::Png(_),
            marked: true
        })
    ));

    let original = std::env::temp_dir().join(format!(
        "CopiaGo-test-{:?}.PNG",
        windows::core::GUID::new().unwrap()
    ));
    std::fs::write(&original, PNG).unwrap();
    let files = std::slice::from_ref(&original);
    let stale = clipboard.sequence_number();
    let prepared = PreparedFiles::new(files.to_vec());
    assert!(prepared.image.is_some());
    assert!(std::fs::write(&original, b"replaced").is_err());
    clipboard.write_text(TEXT).unwrap();
    assert!(!clipboard.publish_files(prepared, stale).unwrap());
    clipboard.write_files(files).unwrap();
    assert!(clipboard.paste_file.borrow().is_none());
    OpenClipboardGuard::run(external.0, |open| {
        assert_eq!(open.file_list()?, files);
        assert!(open.available(clipboard.formats.excluded));
        assert!(open.available(clipboard.formats.drop_effect));
        assert!(open.available(clipboard.formats.png));
        open.with_data(CF_DIBV5.into(), |data| {
            assert_dib_pixels(data);
            Ok(())
        })
    })
    .unwrap();
    std::fs::write(&original, b"invalid").unwrap();
    clipboard.write_files(files).unwrap();
    OpenClipboardGuard::run(external.0, |open| {
        assert_eq!(open.file_list()?, files);
        assert!(!open.available(CF_DIBV5.into()));
        Ok(())
    })
    .unwrap();
    std::fs::remove_file(original).unwrap();

    clipboard.write_image(PNG).unwrap();
    let path = clipboard.paste_file.borrow().as_ref().unwrap().path.clone();
    let formats = clipboard.formats;
    drop(clipboard);
    assert!(!path.exists());
    OpenClipboardGuard::run(external.0, |open| {
        assert!(!open.available(CF_HDROP.into()));
        assert!(!open.available(formats.drop_effect));
        assert!(open.available(formats.excluded));
        open.with_data(formats.png, |bytes| {
            assert_eq!(image::png_payload(bytes)?, PNG);
            Ok(())
        })?;
        open.with_data(CF_DIBV5.into(), |data| {
            assert_dib_pixels(data);
            Ok(())
        })
    })
    .unwrap();

    // Another window holds the clipboard through every attempt to detach.
    let clipboard = Clipboard::new(window.0).unwrap();
    clipboard.write_image(PNG).unwrap();
    let path = clipboard.paste_file.borrow().as_ref().unwrap().path.clone();
    OpenClipboardGuard::run(external.0, |open| {
        drop(clipboard);
        assert_eq!(open.file_list()?, std::slice::from_ref(&path));
        assert_eq!(std::fs::read(&path).unwrap(), PNG);
        Ok(())
    })
    .unwrap();
    cleanup_paste_files();
    assert!(path.exists());
    replace(
        external.0,
        [(
            CF_HDROP.into(),
            OwnedMemory::from_bytes(&encode_file_list(&test_paths()).unwrap()).unwrap(),
        )],
    );
    cleanup_paste_files();
    assert!(!path.exists());

    eprintln!(
        "Native clipboard text, PNG, DIBV5, DIB, files, markers, limits and notifications verified. PNG write: {write_png:?}."
    );
}

/// Exercise delayed text and PNG under the same lock as the resume read.
/// Keep this inside the single opt-in test that owns the system clipboard.
fn delayed_rendering(clipboard: &Clipboard, external: &MessageWindow) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::WM_RENDERFORMAT,
    };
    static COMPETING_OPEN: AtomicBool = AtomicBool::new(true);

    unsafe extern "system" fn render(
        hwnd: HWND,
        msg: u32,
        w: usize,
        l: isize,
        _: usize,
        png: usize,
    ) -> isize {
        if msg == WM_RENDERFORMAT && w == png {
            // A NULL-window monitor must not get in and close the reader's
            // clipboard. Delayed rendering makes the overlap deterministic.
            let opened = thread::spawn(|| {
                // SAFETY: Read-only probe. Close only a successful open.
                unsafe {
                    if OpenClipboard(null_mut()) == 0 {
                        return false;
                    }
                    CloseClipboard();
                    true
                }
            })
            .join()
            .unwrap_or(true);
            COMPETING_OPEN.store(opened, Ordering::Relaxed);
            if let Ok(data) = OwnedMemory::from_bytes(PNG)
                // SAFETY: Windows requested this format and takes the handle on success.
                && !unsafe { SetClipboardData(w as u32, data.handle()) }.is_null()
            {
                data.transfer();
            }
            return 0;
        }
        if msg == WM_RENDERFORMAT && w == CF_UNICODETEXT as usize {
            if let Ok(bytes) = encode_text(TEXT)
                && let Ok(data) = OwnedMemory::from_bytes(&bytes)
                // SAFETY: The requester holds the clipboard open. A successful
                // SetClipboardData transfers this movable allocation to Windows.
                && !unsafe { SetClipboardData(CF_UNICODETEXT.into(), data.handle()) }.is_null()
            {
                data.transfer();
            }
            return 0;
        }
        // SAFETY: Forward unchanged arguments through the same subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }

    assert_ne!(
        // SAFETY: The external test window belongs to this thread. No borrowed context.
        unsafe { SetWindowSubclass(external.0, Some(render), 1, clipboard.formats.png as usize) },
        0
    );
    OpenClipboardGuard::run(external.0, |open| {
        open.empty()?;
        // SAFETY: The owner supplies the text later in WM_RENDERFORMAT.
        unsafe { SetClipboardData(CF_UNICODETEXT.into(), null_mut()) };
        Ok(())
    })
    .unwrap();
    let reading = ReadSequence::new(clipboard.sequence_number());
    assert!(matches!(
        clipboard.read_if_current(&reading).map(|copy| copy.content),
        Ok(ClipboardRead::Text(text)) if text == TEXT
    ));
    assert!(reading.matches(clipboard.sequence_number()));
    OpenClipboardGuard::run(external.0, |open| {
        open.empty()?;
        // SAFETY: The external owner renders the PNG in the callback above.
        unsafe { SetClipboardData(clipboard.formats.png, null_mut()) };
        Ok(())
    })
    .unwrap();
    let image = ReadSequence::new(clipboard.sequence_number());
    let result = clipboard.image_reader().unwrap().read_if_current(&image);
    assert!(
        !COMPETING_OPEN.load(Ordering::Relaxed),
        "concurrent reader opened the clipboard"
    );
    assert!(matches!(result.unwrap().content, ClipboardRead::Png(bytes) if bytes == PNG));
    assert!(image.matches(clipboard.sequence_number()));
    assert_ne!(
        // SAFETY: Remove the callback from the same live window on its owner thread.
        unsafe { RemoveWindowSubclass(external.0, Some(render), 1) },
        0
    );
    replace(
        external.0,
        [(
            CF_UNICODETEXT.into(),
            OwnedMemory::from_bytes(&encode_text("next").unwrap()).unwrap(),
        )],
    );
    assert!(!reading.matches(clipboard.sequence_number()));
}

fn replace(owner: HWND, formats: impl IntoIterator<Item = (u32, OwnedMemory)>) {
    OpenClipboardGuard::run(owner, |open| {
        open.empty()?;
        for (format, data) in formats {
            open.set(format, data)?;
        }
        Ok(())
    })
    .expect("replace clipboard as an external Windows application");
}

fn test_paths() -> [PathBuf; 2] {
    [
        PathBuf::from(r"C:\CopiaGo-clipboard-test\照片 🚀.png"),
        PathBuf::from(r"C:\CopiaGo-clipboard-test\notes.txt"),
    ]
}

fn oversized_png() -> Vec<u8> {
    let mut data = PNG.to_vec();
    data[16..20].copy_from_slice(&10_001u32.to_be_bytes());
    data[20..24].copy_from_slice(&5_000u32.to_be_bytes());
    data
}

fn dib24() -> Vec<u8> {
    let mut bytes = vec![0; 48];
    bytes[..4].copy_from_slice(&40u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&2i32.to_le_bytes());
    bytes[8..12].copy_from_slice(&1i32.to_le_bytes());
    bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&24u16.to_le_bytes());
    bytes[40..48].copy_from_slice(&[9, 8, 7, 6, 5, 4, 0, 0]);
    bytes
}

fn assert_png_pixels(png: &[u8], expected: &[u8]) {
    let (mut dib, _) = prepare_image_write(png).expect("decode PNG for pixel validation");
    dib.with_bytes(|data| {
        assert!(data.get(DIB_V5_HEADER_BYTES..) == Some(expected));
    })
    .unwrap();
}

fn assert_dib_pixels(data: &[u8]) {
    assert!(data.starts_with(&(DIB_V5_HEADER_BYTES as u32).to_le_bytes()));
    assert!(data.get(DIB_V5_HEADER_BYTES..DIB_V5_HEADER_BYTES + PIXELS.len()) == Some(PIXELS));
}

impl MessageWindow {
    fn wait_for_update(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MaybeUninit::<MSG>::uninit();
        while Instant::now() < deadline {
            // SAFETY: The window belongs to this thread and message is a writable MSG.
            let pending = unsafe {
                PeekMessageW(
                    message.as_mut_ptr(),
                    self.0,
                    WM_CLIPBOARDUPDATE,
                    WM_CLIPBOARDUPDATE,
                    PM_REMOVE,
                )
            };
            if pending != 0 {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("native Windows clipboard listener did not receive WM_CLIPBOARDUPDATE");
    }
}

#[test]
fn shell_drop_names_and_count_limit_without_touching_the_clipboard() {
    let paths = test_paths();
    let encoded = OwnedMemory::from_bytes(&encode_file_list(&paths).unwrap()).unwrap();
    // SAFETY: The local owner retains the shell allocation for the call.
    let actual = unsafe { OpenClipboardGuard::read_hdrop(encoded.handle()) }.unwrap();
    assert_eq!(actual, paths);
    let many = vec![paths[0].clone(); 129];
    let encoded = OwnedMemory::from_bytes(&encode_file_list(&many).unwrap()).unwrap();
    // SAFETY: The local owner retains the shell allocation for the call.
    let result = unsafe { OpenClipboardGuard::read_hdrop(encoded.handle()) };
    assert!(matches!(result, Err(ClipboardError::InvalidFileList)));
}

#[test]
fn shell_cut_unknown_or_ambiguous_effects_never_authorize_picture_sync() {
    for effect in [0u32, 2, 3, 4, 6, 7, u32::MAX] {
        assert!(!is_copy_effect(&effect.to_le_bytes()));
    }
    for effect in [1u32, 5] {
        assert!(is_copy_effect(&effect.to_le_bytes()));
    }
    assert!(!is_copy_effect(&[1]));
}
