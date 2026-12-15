//! Plan from checked handles before reading. Only inline ZIPs live in memory.
use super::*;
use std::{io::Seek, os::windows::ffi::OsStrExt, ptr::null_mut};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME, Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE,
    System::SystemInformation::GetLocalTime,
};

struct Entry {
    file: fs::File,
    name: String,
    size: u64,
    modified: u64,
}

fn unique_name(name: &str, names: &mut HashSet<String>) -> String {
    let mut unique = name.to_owned();
    let mut n = 2;
    while !names.insert(unique.to_lowercase()) {
        unique = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{name} ({n})"),
        };
        n += 1;
    }
    unique
}

pub(super) fn prepare_payload(
    paths: &[PathBuf],
    shortcut: bool,
    zip_single: bool,
    id: u64,
    mut progress: impl FnMut(u64, u64) -> Result<(), PrepareError>,
) -> Prepared {
    if !(1..=128).contains(&paths.len()) {
        return Err(PrepareError::Unsupported);
    }
    let single = paths.len() == 1;
    let direct = single && !shortcut && !zip_single;
    let mut names = HashSet::new();
    let mut entries = Vec::with_capacity(paths.len());
    let mut renamed = 0;
    let mut total = 0u64;
    // Stored ZIP without extras: EOCD + one pair of headers per entry.
    // ZIP64 adds bytes only for archives that already exceed the inline budget.
    let mut overhead = 22u64;
    for (index, path) in paths.iter().enumerate() {
        let base = path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or(PrepareError::Unsupported)?;
        let name = unique_name(base, &mut names);
        if name != base {
            renamed += 1;
        }
        overhead += 30 + 46 + 2 * name.len() as u64;
        let limit = if !single {
            u64::MAX
        } else if direct {
            MAX_OUTBOUND_BYTES as u64
        } else {
            MAX_OUTBOUND_BYTES as u64 - overhead
        };
        let (file, size) = open_local(path, limit).inspect_err(|err| {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=open item={} result={err:?}",
                index + 1
            ));
        })?;
        if size > limit {
            if !shortcut {
                return Err(PrepareError::NeedsShortcut);
            }
            return Ok(Payload::Stream {
                file,
                name,
                size,
                bundle: false,
            });
        }
        total = total.checked_add(size).ok_or(PrepareError::Archive)?;
        let modified = file.metadata()?.last_write_time();
        entries.push(Entry {
            file,
            name,
            size,
            modified,
        });
    }
    if direct {
        if total == 0 {
            return Err(PrepareError::Empty);
        }
        let ext = paths[0]
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let uti = copiago_core::clip::FILE_TYPES
            .iter()
            .find_map(|&(suffix, ty)| ext.eq_ignore_ascii_case(suffix).then_some(ty))
            .unwrap_or("public.data");
        let mut data = Vec::with_capacity(total as usize);
        copy_checked(&mut entries[0], &mut data, &mut vec![0; 256 * 1024], |_| {
            Ok(())
        })?;
        return Ok(Payload::Inline(data, FileDelivery::Direct(uti)));
    }
    let predicted = total.checked_add(overhead).ok_or(PrepareError::Archive)?;
    // Shortcuts extracts clipboard ZIPs but saves downloads intact. Always
    // download a multi-selection as one ZIP, independent of the inline limit.
    let stream = !single && shortcut;
    if !shortcut && predicted > MAX_OUTBOUND_BYTES as u64 {
        return Err(PrepareError::NeedsShortcut);
    }
    diagnostic::event(format_args!(
        "event=file_push id={id} stage=archive count={} input_bytes={total} renamed={renamed} stream={stream}",
        entries.len()
    ));
    if !stream {
        let buffer = Cursor::new(Vec::with_capacity(predicted as usize));
        let data = write_zip(buffer, &mut entries, id, |_| Ok(()))?.into_inner();
        if data.len() > MAX_OUTBOUND_BYTES {
            return Err(PrepareError::Archive);
        }
        return Ok(Payload::Inline(
            data,
            if shortcut {
                FileDelivery::Shortcut
            } else {
                FileDelivery::Zip
            },
        ));
    }
    // A batch of empty files still has a valid archive, but no bytes to pack.
    if total != 0 {
        progress(0, total)?;
    }
    let name = bundle_name();
    let path = std::env::temp_dir().join(format!("copiago-{}-{id}-{name}.tmp", std::process::id()));
    let started = Instant::now();
    let mut last = started;
    let file = temporary(&path, predicted).inspect_err(|err| {
        diagnostic::event(format_args!(
            "event=file_push id={id} stage=temporary required_bytes={predicted} result={err:?}"
        ));
    })?;
    let mut file = write_zip(file, &mut entries, id, |done| {
        if last.elapsed().as_secs() >= 5 {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=packing bytes={done} total={total} pack_ms={}",
                started.elapsed().as_millis()
            ));
            last = Instant::now();
        }
        progress(done, total)
    })?;
    let size = file.metadata()?.len();
    file.rewind().map_err(|_| PrepareError::Storage)?;
    diagnostic::event(format_args!(
        "event=file_push id={id} stage=packed bytes={size} pack_ms={}",
        started.elapsed().as_millis()
    ));
    Ok(Payload::Stream {
        file,
        name,
        size,
        bundle: true,
    })
}

fn temporary(path: &Path, needed: u64) -> Result<fs::File, PrepareError> {
    check_local_drive(path).map_err(|_| PrepareError::Storage)?;
    let parent = path.parent().ok_or(PrepareError::Storage)?;
    let wide: Vec<u16> = parent.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: The directory is NUL terminated and the single output is writable.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null_mut(), null_mut()) };
    if ok != 0 && free < needed {
        return Err(PrepareError::NoSpace(needed));
    }

    // Exclusive creation and sharing. Windows removes the staging file when
    // the last handle closes, even if the process exits during packaging.
    fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| PrepareError::Storage)
}

fn bundle_name() -> String {
    let mut time = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
    // SAFETY: GetLocalTime initializes the writable SYSTEMTIME before we read it.
    let time = unsafe {
        GetLocalTime(time.as_mut_ptr());
        time.assume_init()
    };
    format!(
        "CopiaGo-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}.zip",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

fn write_zip<W: Write + Seek>(
    out: W,
    entries: &mut [Entry],
    id: u64,
    mut progress: impl FnMut(u64) -> Result<(), PrepareError>,
) -> Result<W, PrepareError> {
    let mut zip = ZipWriter::new(out);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut buffer = vec![0; 256 * 1024];
    let mut done = 0;
    for (index, entry) in entries.iter_mut().enumerate() {
        zip.start_file(
            &entry.name,
            options.large_file(entry.size >= u32::MAX as u64),
        )
        .map_err(zip_error)?;
        let mut copied = 0;
        copy_checked(entry, &mut zip, &mut buffer, |n| {
            copied = n;
            progress(done + n)
        })
        .inspect_err(|err| {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=pack_item item={} item_bytes={} copied={copied} result={err:?}",
                index + 1, entry.size
            ));
        })?;
        done += entry.size;
    }
    zip.finish().map_err(zip_error)
}

fn zip_error(error: zip::result::ZipError) -> PrepareError {
    match error {
        zip::result::ZipError::Io(_) => PrepareError::Storage,
        _ => PrepareError::Archive,
    }
}

fn copy_checked(
    entry: &mut Entry,
    out: &mut impl Write,
    buf: &mut [u8],
    mut progress: impl FnMut(u64) -> Result<(), PrepareError>,
) -> Result<(), PrepareError> {
    let mut copied = 0;
    while copied < entry.size {
        let count = (entry.size - copied).min(buf.len() as u64) as usize;
        let n = entry.file.read(&mut buf[..count])?;
        if n == 0 {
            return Err(PrepareError::Changed);
        }
        out.write_all(&buf[..n])
            .map_err(|_| PrepareError::Storage)?;
        copied += n as u64;
        progress(copied)?;
    }
    let after = entry.file.metadata()?;
    if after.len() != entry.size || after.last_write_time() != entry.modified {
        return Err(PrepareError::Changed);
    }
    Ok(())
}
