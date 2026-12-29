//! Synthetic, local-only inputs for the Windows transfer checklist.
//! Always create a new directory so reruns cannot replace user files or reuse QA markers.
use std::{
    env,
    fs::{self, File},
    io::{self, Seek, SeekFrom, Write},
    path::Path,
    process::Command,
};

const MIB: u64 = 1 << 20;

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let usage = || io::Error::other("usage: roadmap_samples <new-directory> [--video | --large]");
    let dir = args.next().ok_or_else(usage)?;
    let option = args.next();
    let large = option.as_deref() == Some("--large".as_ref());
    if args.next().is_some()
        || (option.is_some() && !large && option.as_deref() != Some("--video".as_ref()))
    {
        return Err(usage());
    }
    let dir = Path::new(&dir);
    fs::create_dir(dir)?;
    fs::write(
        dir.join("CopiaGo-check.txt"),
        "CopiaGo 24680\n你好，文件传输。\n",
    )?;
    fs::write(dir.join("empty.txt"), [])?;
    pdf(&dir.join("中文名 报告.pdf"))?;
    for group in ["A", "B"] {
        let sub = dir.join(group);
        fs::create_dir(&sub)?;
        fs::write(sub.join("same.txt"), format!("CopiaGo sample {group}\n"))?;
    }
    #[cfg(windows)]
    image_samples(dir)?;
    for count in [2, 4, 16, 20, 101, 128, 129] {
        let sub = dir.join(format!("batch-{count:03}"));
        fs::create_dir(&sub)?;
        for i in 1..=count {
            fs::write(
                sub.join(format!("batch-{count:03}-{i:03}.txt")),
                format!("{i}/{count}\n"),
            )?;
        }
    }
    // A single Stored entry uses EOCD + local and central headers, with two UTF-8 names.
    for i in 0..3 {
        let name = format!("limit-{i}.bin");
        let overhead = 22 + 30 + 46 + 2 * name.len() as u64;
        File::create_new(dir.join(name))?.set_len(32 * MIB + i - 1 - overhead)?;
    }
    if option.is_some() {
        videos(dir, large)?;
    }
    Ok(())
}

/// A real one-page PDF that can be opened on the phone without a PDF writer on the PC.
fn pdf(path: &Path) -> io::Result<()> {
    let text = "BT /F1 18 Tf 32 92 Td (CopiaGo PDF 24680) Tj ET\n";
    let contents = format!("<< /Length {} >>\nstream\n{text}endstream", text.len());
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 180] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        &contents,
    ];
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        writeln!(bytes, "{} 0 obj\n{object}\nendobj", index + 1)?;
    }
    let xref = bytes.len();
    writeln!(bytes, "xref\n0 6\n0000000000 65535 f ")?;
    for offset in offsets {
        writeln!(bytes, "{offset:010} 00000 n ")?;
    }
    writeln!(
        bytes,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )?;
    fs::write(path, bytes)
}

/// Pad a playable five-second MP4 with an ISO BMFF free box, without allocating GiBs.
fn videos(dir: &Path, large: bool) -> io::Result<()> {
    let seed = dir.join("CopiaGo-small.mp4");
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-n",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=480x270:rate=24",
            "-t",
            "5",
            "-an",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "24",
            "-movflags",
            "+faststart",
        ])
        .arg(&seed)
        .status()?;
    if !result.success() {
        return Err(io::Error::other("ffmpeg failed to encode the MP4 sample"));
    }
    let clip = fs::read(&seed)?;
    let mut sizes = vec![("small", 2), ("after", 2), ("256", 256)];
    if large {
        sizes.push(("3072", 3072));
    }
    for (suffix, mib) in sizes {
        let size = mib * MIB;
        let free = size
            .checked_sub(clip.len() as u64)
            .filter(|&n| n >= 8)
            .ok_or_else(|| io::Error::other("encoded video exceeds target size"))?;
        let mut file = if suffix == "small" {
            let mut file = File::options().write(true).open(&seed)?;
            file.seek(SeekFrom::End(0))?;
            file
        } else {
            let mut file = File::create_new(dir.join(format!("CopiaGo-{suffix}.mp4")))?;
            file.write_all(&clip)?;
            file
        };
        file.write_all(&(free as u32).to_be_bytes())?;
        file.write_all(b"free")?;
        file.set_len(size)?;
    }
    Ok(())
}

/// Numbered, synthetic images make reordering, duplicate files and incorrect
/// rotation visible in both Explorer thumbnails and the phone's photo library.
#[cfg(windows)]
fn image_samples(dir: &Path) -> io::Result<()> {
    use copiago_win::image::{BgraImage, encode_png};
    let folder = dir.join("images-010");
    fs::create_dir(&folder)?;
    let mixed = dir.join("mixed");
    fs::create_dir(&mixed)?;
    fs::copy(dir.join("中文名 报告.pdf"), mixed.join("中文名 报告.pdf"))?;
    let digits = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
    ];
    for index in 1..=10 {
        let mut pixels = Vec::with_capacity(400 * 300 * 4);
        for y in 0..300 {
            for x in 0..400 {
                let color =
                    if (60..340).contains(&x) && (50..250).contains(&y) && (x - 60) / 40 != 3 {
                        let col = (x - 60) / 40;
                        let digit = if col < 3 { index / 10 } else { index % 10 };
                        digits[digit][(y - 50) / 40] & (4 >> (col % 4)) != 0
                    } else {
                        x < 36 && y < 36
                    };
                let bgra = if color {
                    [255, 255, 255, 255]
                } else {
                    [
                        110 + (index * 13) as u8,
                        52 + (index % 4 * 24) as u8,
                        130 - (index * 11) as u8,
                        255,
                    ]
                };
                pixels.extend_from_slice(&bgra);
            }
        }
        let image = BgraImage::from_bgra(400, 300, pixels).map_err(io::Error::other)?;
        let png = encode_png(&image).map_err(io::Error::other)?;
        let name = format!("照片 {index:02}.png");
        fs::write(folder.join(&name), &png)?;
        if index <= 2 {
            fs::write(mixed.join(&name), &png)?;
        }
    }
    Ok(())
}
