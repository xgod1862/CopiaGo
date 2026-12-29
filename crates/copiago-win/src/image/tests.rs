use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Instant;

use windows::Win32::Graphics::Imaging::GUID_WICPixelFormat24bppBGR;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::*;

const THUMBNAIL_CHILD: &str = "COPIAGO_WIC_THUMBNAIL_CHILD";
const JPEG_WIDTH: u32 = 8_000;
const JPEG_HEIGHT: u32 = 6_000;
const PEAK_LIMIT_BYTES: usize = 30_000_000;

#[test]
fn long_png_preview_streams_the_original() -> Result<()> {
    let size = ImageSize::checked(1200, 20000)?;
    let png = with_factory(|factory| {
        encode_png_with(factory, size, PngTarget::Transfer, |frame| {
            let rows = vec![255; size.stride() as usize * 20];
            for _ in 0..1000 {
                // SAFETY: rows contains twenty complete BGRA rows.
                unsafe { frame.WritePixels(20, size.stride(), &rows)? };
            }
            Ok(())
        })
    })?;
    let image = decode_preview(&png, 1600, 1600)?;
    assert_eq!(image.dimensions(), (96, 1600));
    let bottom = preview_region(&png, [100, 19000, 800, 1000], 1600)?;
    assert_eq!(bottom.dimensions(), (800, 1000));
    assert!(preview_region(&png, [100, 19001, 800, 1000], 1600).is_err());
    Ok(())
}

#[test]
fn preview_scales_large_jpeg_from_the_original() -> Result<()> {
    let jpeg = synthetic_jpeg()?;
    let image = decode_preview(&jpeg, 1600, 1600)?;
    assert_eq!(image.dimensions(), (1600, 1200));
    Ok(())
}

#[test]
fn jpeg_thumbnail_uses_bounded_memory() {
    if std::env::var_os(THUMBNAIL_CHILD).is_some() {
        measure_thumbnail();
        return;
    }

    let jpeg = synthetic_jpeg().expect("generate synthetic 48 MP JPEG");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "image::tests::jpeg_thumbnail_uses_bounded_memory",
            "--nocapture",
        ])
        .env(THUMBNAIL_CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Generation stays in the parent, so its encoder allocations cannot
    // contribute to the child's lifetime high-water marks.
    let send = child.stdin.take().unwrap().write_all(&jpeg);
    let output = child.wait_with_output().unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("peak_working_set_bytes="),
        "{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    send.unwrap();
    print!("{report}");
}

#[test]
#[ignore = "measures the offline HEIC decoder in a fresh release process"]
fn heic_thumbnail_uses_bounded_memory() {
    if std::env::var_os(THUMBNAIL_CHILD).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "image::tests::heic_thumbnail_uses_bounded_memory",
                "--ignored",
                "--nocapture",
            ])
            .env(THUMBNAIL_CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let request = Request::Thumbnail(96, 96);
    for bytes in [
        include_bytes!("fixtures/single-12mp.heic").as_slice(),
        include_bytes!("fixtures/alpha-grid.heic").as_slice(),
    ] {
        assert!(matches!(
            builtin(bytes, request),
            Err(ImageError::ImageTooLarge)
        ));
    }
    let (image, _) = builtin(include_bytes!("fixtures/hlg-grid-48mp.heic"), request).unwrap();
    assert_eq!(image.dimensions(), (96, 72));
    let png = encode_png(&image).unwrap();
    let counters = memory_peaks();
    println!(
        "png_bytes={} peak_working_set_bytes={} peak_private_commit_bytes={}",
        png.len(),
        counters.PeakWorkingSetSize,
        counters.PeakPagefileUsage
    );
    assert!((1..PEAK_LIMIT_BYTES).contains(&counters.PeakWorkingSetSize));
    assert!((1..PEAK_LIMIT_BYTES).contains(&counters.PeakPagefileUsage));
}

fn measure_thumbnail() {
    let mut jpeg = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut jpeg)
        .unwrap();
    let started = Instant::now();
    let preview = decode_scaled(&jpeg, 96, 96).expect("decode 48 MP JPEG to a thumbnail");
    let decode_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let png = encode_png(&preview).expect("encode the thumbnail to PNG");
    let total_ms = started.elapsed().as_secs_f64() * 1_000.0;

    assert_eq!(preview.dimensions(), (96, 72));
    assert_eq!(preview.pixels().len(), 96 * 72 * 4);
    let middle = &preview.pixels()[36 * 96 * 4..];
    let red = &middle[24 * 4..25 * 4];
    let green = &middle[72 * 4..73 * 4];
    assert!(red[2] > 160 && red[1] < 100 && red[3] == 255);
    assert!(green[1] > 160 && green[2] < 100 && green[3] == 255);

    let counters = memory_peaks();
    let working_set = counters.PeakWorkingSetSize;
    let private_commit = counters.PeakPagefileUsage;
    println!(
        "input={}x{} jpeg_bytes={} thumbnail=96x72 png_bytes={} decode_ms={decode_ms:.2} \
         total_ms={total_ms:.2} peak_working_set_bytes={working_set} \
         peak_private_commit_bytes={private_commit}",
        JPEG_WIDTH,
        JPEG_HEIGHT,
        jpeg.len(),
        png.len(),
    );
    assert!((1..PEAK_LIMIT_BYTES).contains(&working_set));
    assert!((1..PEAK_LIMIT_BYTES).contains(&private_commit));
}

pub(crate) fn memory_peaks() -> PROCESS_MEMORY_COUNTERS {
    let len = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: len,
        // SAFETY: All fields are integers, for which zero is a valid value.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: The pseudo-handle names this process and counters is writable for len bytes.
    let success = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, len) };
    assert_ne!(success, 0, "{}", std::io::Error::last_os_error());
    counters
}

fn synthetic_jpeg() -> Result<Vec<u8>> {
    const ROWS_PER_WRITE: u32 = 8;
    let stride = JPEG_WIDTH * 3;
    let mut rows = vec![0; (stride * ROWS_PER_WRITE) as usize];
    let (pixels, _) = rows.as_chunks_mut::<3>();
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = index as u32 % JPEG_WIDTH;
        let shade = ((x / 16) % 8 * 6) as u8;
        *pixel = if x < JPEG_WIDTH / 2 {
            [24, 45 + shade, 220]
        } else {
            [30, 200, 24 + shade]
        };
    }
    with_factory(|factory| {
        // SAFETY: All COM objects are used in the active apartment. Each
        // WritePixels call provides exactly ROWS_PER_WRITE valid BGR rows.
        unsafe {
            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, null_mut())?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(JPEG_WIDTH, JPEG_HEIGHT)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            assert_eq!(format, GUID_WICPixelFormat24bppBGR);
            for _ in 0..JPEG_HEIGHT / ROWS_PER_WRITE {
                frame.WritePixels(ROWS_PER_WRITE, stride, &rows)?;
            }
            frame.Commit()?;
            encoder.Commit()?;
            read_encoded_stream(&stream, MAX_IMAGE_BYTES)
        }
    })
}

const PROGRESSIVE_CHILD: &str = "COPIAGO_PROGRESSIVE_THUMBNAIL_CHILD";

/// A 48 MP progressive JPEG cannot be shrunk while decoding. Scaled decoding
/// must stay within the transient budget: it either uses the embedded preview
/// or reports `ImageTooLarge` so the popup shows the generic image icon.
/// Point `COPIAGO_PROGRESSIVE_JPEG` at such a file (e.g. Pillow `progressive=True`).
#[test]
#[ignore = "needs COPIAGO_PROGRESSIVE_JPEG pointing at a large progressive JPEG"]
fn progressive_jpeg_thumbnail_uses_bounded_memory() {
    if std::env::var_os(PROGRESSIVE_CHILD).is_some() {
        let mut jpeg = Vec::new();
        std::io::stdin()
            .lock()
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut jpeg)
            .unwrap();
        let outcome = match decode_scaled(&jpeg, 96, 96) {
            Ok(preview) => format!(
                "thumbnail={}x{}",
                preview.dimensions().0,
                preview.dimensions().1
            ),
            Err(ImageError::ImageTooLarge) => "fallback=icon".to_string(),
            Err(other) => panic!("unexpected error: {other}"),
        };
        let counters = memory_peaks();
        println!(
            "{outcome} peak_working_set_bytes={} peak_private_commit_bytes={}",
            counters.PeakWorkingSetSize, counters.PeakPagefileUsage
        );
        assert!((1..PEAK_LIMIT_BYTES).contains(&counters.PeakWorkingSetSize));
        assert!((1..PEAK_LIMIT_BYTES).contains(&counters.PeakPagefileUsage));
        return;
    }
    let path = std::env::var_os("COPIAGO_PROGRESSIVE_JPEG").expect("set COPIAGO_PROGRESSIVE_JPEG");
    let jpeg = std::fs::read(path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "image::tests::progressive_jpeg_thumbnail_uses_bounded_memory",
            "--ignored",
            "--nocapture",
        ])
        .env(PROGRESSIVE_CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let send = child.stdin.take().unwrap().write_all(&jpeg);
    let output = child.wait_with_output().unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("peak_working_set_bytes="),
        "{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    send.unwrap();
    print!("{report}");
}

#[test]
fn large_local_png_does_not_expand_the_encoded_input_or_relay_budget() {
    let large = ImageSize::checked(8000, 6000).unwrap();
    assert!(PngTarget::Clipboard.limit(large) > large.pixel_bytes());
    assert_eq!(PngTarget::Transfer.limit(large), 64 * 1024 * 1024);
    assert!(check_encoded_size(MAX_IMAGE_BYTES + 1).is_err());
    assert!(ImageSize::checked(10_000, 5_001).is_err());
    assert_eq!(
        PngTarget::Clipboard.limit(ImageSize::checked(128, 64).unwrap()),
        MAX_IMAGE_BYTES
    );
}

#[test]
fn clipboard_png_above_the_transfer_limit_still_has_a_history_thumbnail() -> Result<()> {
    // Repeat a block larger than the DEFLATE window so WIC produces a real
    // oversized PNG without needing a 64 MiB fixture or a full source bitmap.
    let size = ImageSize::checked(4160, 4096)?;
    let mut rows = vec![0; size.stride() as usize * 4];
    let mut state = 1_u32;
    for pixel in rows.as_chunks_mut::<4>().0 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *pixel = state.to_le_bytes();
    }
    let png = with_factory(|factory| {
        encode_png_with(factory, size, PngTarget::Clipboard, |frame| {
            for _ in 0..size.height / 4 {
                // SAFETY: rows contains four complete BGRA rows.
                unsafe { frame.WritePixels(4, size.stride(), &rows)? };
            }
            Ok(())
        })
    })?;
    assert!(png.len() > MAX_IMAGE_BYTES);
    assert!(matches!(
        decode_preview(&png, 88, 56),
        Err(ImageError::ImageTooLarge)
    ));
    assert!(matches!(
        crate::clipboard::PreparedImage::in_memory(&png),
        Err(crate::clipboard::ClipboardError::ImageTooLarge)
    ));
    let thumbnail = prepared_png_thumbnail(&png, 88, 56)?;
    assert_eq!(decode(&thumbnail)?.dimensions(), (57, 56));
    assert!(matches!(
        png_for_device(png),
        Err(ImageError::ImageTooLarge)
    ));
    Ok(())
}

#[test]
fn prepared_heic_thumbnail_uses_the_clipboard_orientation() {
    let mut prepared =
        crate::clipboard::PreparedImage::in_memory(include_bytes!("fixtures/two-colors.heic"))
            .unwrap();
    let png = prepared.thumbnail_png(88, 56).unwrap();
    let thumbnail = decode(&png).unwrap();
    assert_eq!(thumbnail.dimensions(), (88, 53));
    assert!(thumbnail.pixels()[22 * 4 + 2] > 180);
    assert!(thumbnail.pixels()[66 * 4 + 1] > 160);
}
